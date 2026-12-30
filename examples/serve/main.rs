//! A server that clients on other machines can join, with a computer player in it already.
//!
//! ```text
//! cargo run --example serve -- /path/to/id1 lqdm1 0.0.0.0:8080
//! ```
//!
//! Clients join with `connect ws://address:8080`, or with `connect ws://address:8080/key` if the
//! variable `SEISMON_KEY` holds a key.
//!
//! If the variable `SEISMON_TELL` holds an address, whoever connects to it is told how the players
//! are doing, the computer player first.

mod bot;
mod tell;

use std::{
    thread,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use seismon::{
    common::net::{
        LOCAL_CLIENT_ID, NETQUAKE, ServerCmd, ServerCmdDecoder, ServerMessage, SignOnStage,
        line::Door,
    },
    headless::{HeadlessConfig, HeadlessServer},
    server::{ServerCtx, remote::let_in_remote_clients},
};

/// How often the server ticks, and tells its clients.
const TICK: Duration = Duration::from_millis(25);

/// How many players there can be.
const SLOTS: u16 = 16;

fn main() {
    let [dir, map, address] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .expect("the path of the id1 directory, a level and the address to listen on");
    let key = std::env::var("SEISMON_KEY").ok().filter(|key| !key.is_empty());
    let door = Door::open(&address, key).unwrap_or_else(|e| panic!("listen on {address}: {e}"));
    println!("listening on {}", door.address());
    let mut teller = std::env::var("SEISMON_TELL").ok().map(|address| {
        tell::Teller::open(&address).unwrap_or_else(|e| panic!("listen on {address}: {e}"))
    });
    if let Some(address) = teller.as_ref().and_then(|teller| teller.address().ok()) {
        println!("telling on {address}");
    }

    let mut server =
        HeadlessServer::new(HeadlessConfig { tick: TICK, ..HeadlessConfig::new([dir.into()]) });
    let_in_remote_clients(server.main_mut(), door, LOCAL_CLIENT_ID + 1);
    server.run_cmd("deathmatch 1");
    server.run_cmd(&format!("map {map}"));

    let mut cursor = server.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    let mut decoder = ServerCmdDecoder::new(&NETQUAKE);
    let (mut signed_on, mut next) = (false, Instant::now());
    let mut bot = None;
    let mut tick = 0;
    loop {
        tick += 1;
        server.update();

        let mut told = Vec::new();
        let messages = server.server_world().resource::<Messages<ServerMessage>>();
        for message in cursor.read(messages).filter(|m| m.client_id == LOCAL_CLIENT_ID) {
            message.payload.decode_into(&mut decoder, &mut told);
        }
        for cmd in told {
            let ServerCmd::SignOnStage { stage } = cmd else { continue };
            signed_on = stage == SignOnStage::Done;
            // Another level, or the same one again.
            bot = None;
            match stage {
                SignOnStage::Prespawn => server.string_cmd("prespawn"),
                SignOnStage::ClientInfo => {
                    server.string_cmd("name \"Ranger\"");
                    server.string_cmd("spawn");
                }
                SignOnStage::Begin => server.string_cmd("begin"),
                SignOnStage::Not | SignOnStage::Done => {}
            }
        }
        if signed_on {
            let world = server.server_world_mut();
            if bot.is_none() {
                let start = Instant::now();
                bot = bot::Bot::new(world, LOCAL_CLIENT_ID as u16, tick);
                let knows = bot.as_ref().map_or(0, bot::Bot::knows);
                println!("looked around in {:?}: {knows} spots", start.elapsed());
            }
            let now = ServerCtx::new(world).time();
            let does = bot
                .as_mut()
                .and_then(|bot| bot.think(world, SLOTS, now.as_secs_f32(), TICK.as_secs_f32()));
            if let Some(teller) = &mut teller {
                teller.tell(world, SLOTS, now);
            }
            if let Some(cmd) = does {
                server.send(cmd);
            }
        }

        // Without catching up after a long pause, e.g. while a level loads.
        next = (next + TICK).max(Instant::now() - TICK);
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}
