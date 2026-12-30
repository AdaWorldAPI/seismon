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
//! are doing, the computer player first, and can decide what it is after.
//!
//! To practise deciding, the variable `SEISMON_PRACTICE` holds a number of seconds. Then there are
//! two computer players and nobody else, for so many seconds of the game, which go by as fast as
//! they can: every decision is waited for. `SEISMON_SEED` holds a number that makes it another
//! game.

mod bot;
mod shots;
mod tell;

use std::{
    thread,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use seismon::{
    common::net::{
        ClientCmd, ClientMessage, ClientPayload, LOCAL_CLIENT_ID, MessageKind, NETQUAKE, ServerCmd,
        ServerCmdDecoder, ServerMessage, SignOnStage, line::Door,
    },
    headless::{HeadlessConfig, HeadlessServer},
    server::{ServerCtx, remote::let_in_remote_clients},
};

/// How often the server ticks, and tells its clients.
const TICK: Duration = Duration::from_millis(25);

/// How many players there can be.
const SLOTS: u16 = 16;

/// How many ticks there are between two decisions.
const DECIDES: u64 = 20;

/// How long a decision is waited for when practising.
const PATIENCE: Duration = Duration::from_secs(10);

fn variable<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().filter(|v| !v.is_empty()).and_then(|v| v.parse().ok())
}

/// A client without a screen, and the computer player that plays it.
struct Figure {
    client_id: usize,
    name: &'static str,
    decoder: ServerCmdDecoder,
    /// Whether it asked to be let in.
    called: bool,
    signed_on: bool,
    bot: Option<bot::Bot>,
    /// What it learned of its weapons in the levels before.
    shots: shots::Shots,
}

impl Figure {
    fn new(client_id: usize, name: &'static str) -> Self {
        let decoder = ServerCmdDecoder::new(&NETQUAKE);
        Self {
            client_id,
            name,
            decoder,
            called: false,
            signed_on: false,
            bot: None,
            shots: Default::default(),
        }
    }

    fn send(&self, server: &mut HeadlessServer, cmd: ClientCmd) {
        server.server_world_mut().write_message(ClientMessage {
            client_id: self.client_id,
            kind: MessageKind::Reliable,
            payload: ClientPayload::Structured([cmd].into()),
        });
    }

    /// Signs on as the server asks for it.
    fn hear(&mut self, server: &mut HeadlessServer, messages: &[ServerMessage]) {
        let mut told = Vec::new();
        for message in messages.iter().filter(|m| m.client_id == self.client_id) {
            message.payload.decode_into(&mut self.decoder, &mut told);
        }
        for cmd in told {
            let ServerCmd::SignOnStage { stage } = cmd else { continue };
            self.signed_on = stage == SignOnStage::Done;
            // Another level, or the same one again.
            if let Some(bot) = self.bot.take() {
                self.shots = bot.shots;
            }
            let name = format!("name \"{}\"", self.name);
            let cmds: &[&str] = match stage {
                SignOnStage::Prespawn => &["prespawn"],
                SignOnStage::ClientInfo => &[&name, "spawn"],
                SignOnStage::Begin => &["begin"],
                SignOnStage::Not | SignOnStage::Done => &[],
            };
            for cmd in cmds {
                self.send(server, ClientCmd::StringCmd { cmd: (*cmd).to_owned().into() });
            }
        }
    }
}

fn main() {
    let [dir, map, address] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .expect("the path of the id1 directory, a level and the address to listen on");
    let practice = variable::<f32>("SEISMON_PRACTICE");
    let seed = variable::<u64>("SEISMON_SEED").unwrap_or_default();
    let mut teller = variable::<String>("SEISMON_TELL").map(|address| {
        tell::Teller::open(&address).unwrap_or_else(|e| panic!("listen on {address}: {e}"))
    });
    if let Some(address) = teller.as_ref().and_then(|teller| teller.address().ok()) {
        println!("telling on {address}");
    }

    let mut server =
        HeadlessServer::new(HeadlessConfig { tick: TICK, ..HeadlessConfig::new([dir.into()]) });
    let mut figures = vec![Figure::new(LOCAL_CLIENT_ID, "Ranger")];
    if practice.is_some() {
        figures.push(Figure::new(LOCAL_CLIENT_ID + 1, "Grunt"));
        server.run_cmd(&format!("sv_seed {seed}"));
    } else {
        let door = Door::open(&address, variable("SEISMON_KEY"))
            .unwrap_or_else(|e| panic!("listen on {address}: {e}"));
        println!("listening on {}", door.address());
        let_in_remote_clients(server.main_mut(), door, LOCAL_CLIENT_ID + 1);
    }
    server.run_cmd("deathmatch 1");
    server.run_cmd(&format!("map {map}"));

    let mut cursor = server.server_world().resource::<Messages<ServerMessage>>().get_cursor();
    let mut next = Instant::now();
    // Looks through the eyes of the next player.
    let mut watcher: Option<(u16, bot::Bot)> = None;
    for tick in 1u64.. {
        server.update();
        let messages = server.server_world().resource::<Messages<ServerMessage>>();
        let messages = cursor.read(messages).cloned().collect::<Vec<_>>();
        for figure in &mut figures {
            figure.hear(&mut server, &messages);
        }
        // The server asks only the first by itself.
        if let [first, others @ ..] = &mut figures[..]
            && first.signed_on
        {
            for figure in others.iter_mut().filter(|figure| !figure.called) {
                figure.called = true;
                figure.send(&mut server, ClientCmd::StringCmd { cmd: "prespawn".into() });
            }
        }

        let mut does = Vec::new();
        for (n, figure) in figures.iter_mut().enumerate().filter(|(_, figure)| figure.signed_on) {
            let world = server.server_world_mut();
            let slot = figure.client_id as u16;
            if figure.bot.is_none() {
                let start = Instant::now();
                figure.bot = bot::Bot::new(world, slot, (seed << 32) + 2 * tick + n as u64);
                if let Some(bot) = &mut figure.bot {
                    bot.shots = figure.shots.clone();
                }
                let knows = figure.bot.as_ref().map_or(0, bot::Bot::knows);
                println!("{} looked around in {:?}: {knows} spots", figure.name, start.elapsed());
                // What it knows of the level is of the one before.
                watcher = None;
            }
            let Some(bot) = &mut figure.bot else { continue };
            let time = ServerCtx::new(world).time();
            let now = time.as_secs_f32();
            if practice.is_some_and(|seconds| now > seconds) {
                return;
            }
            if n == 0
                && let Some(teller) = &mut teller
            {
                let due = tick.is_multiple_of(DECIDES).then_some(());
                let first = due.and_then(|()| bot.situation(world, now));
                let other = (1..SLOTS).find(|slot| bot::Player::in_slot(world, *slot).is_some());
                if watcher.as_ref().map(|(slot, _)| *slot) != other {
                    let new = |slot| Some((slot, bot::Bot::new(world, slot, 0)?));
                    watcher = other.and_then(new);
                }
                let second = watcher.as_mut().and_then(|(_, eyes)| {
                    eyes.watch(world, SLOTS, now, TICK.as_secs_f32());
                    due.and_then(|()| eyes.situation(world, now))
                });
                teller.tell(world, SLOTS, time, [first, second], &bot.shots);
                let waits = practice.is_some() && first.is_some();
                let patience = if waits { PATIENCE } else { Duration::ZERO };
                if let Some(want) = teller.want(patience, &mut bot.shots) {
                    bot.decide(bot::Want::from_number(want), now);
                }
            }
            if let Some(cmd) = bot.think(world, SLOTS, now, TICK.as_secs_f32()) {
                does.push((n, cmd));
            }
        }
        for (n, cmd) in does {
            figures[n].send(&mut server, cmd);
        }

        if practice.is_some() {
            // Whoever wants to decide comes before it begins.
            while teller.as_mut().is_some_and(|teller| !teller.is_heard()) {
                teller.as_mut().expect("Checked above").let_in();
                thread::sleep(TICK);
            }
            continue;
        }
        // Without catching up after a long pause, e.g. while a level loads.
        next = (next + TICK).max(Instant::now() - TICK);
        thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}
