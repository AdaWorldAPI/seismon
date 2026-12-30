//! Clients that come in over a line, as from another machine.
//!
//! Needs game data, see [`common::quake_dir`], so it's ignored by default:
//! `SEISMON_QUAKE_DIR=/path/to/id1 cargo test --test remote -- --ignored`.

mod common;

use std::{thread, time::Duration};

use bevy::prelude::*;
use common::{MAX_LOAD_FRAMES, TICK, TestApp, build_app, quake_dir};
use crossbeam_channel::TryRecvError;
use seismon::{
    common::net::{
        ButtonFlags, ClientCmd, NETQUAKE, QAngles, ServerCmd, ServerCmdDecoder, SignOnStage,
        line::{Door, Line},
    },
    server::{parity, remote::let_in_remote_clients},
};

/// A client that signs on by itself, like the game's.
struct Player {
    line: Line,
    decoder: ServerCmdDecoder,
    /// What it was told since it last had to sign on.
    told: Vec<ServerCmd>,
    done: bool,
    levels: usize,
    gone: bool,
}

impl Player {
    fn call(address: &str) -> Self {
        let line = Line::call(address).unwrap();
        let decoder = ServerCmdDecoder::new(&NETQUAKE);
        Player { line, decoder, told: Vec::new(), done: false, levels: 0, gone: false }
    }

    fn say(&self, cmd: ClientCmd) {
        let mut out = Vec::new();
        self.decoder.protocol().encode_client_cmd(&cmd, &mut out).unwrap();
        self.line.send(out);
    }

    fn string(&self, cmd: &str) {
        self.say(ClientCmd::StringCmd { cmd: cmd.to_owned().into() });
    }

    fn listen(&mut self) {
        loop {
            match self.line.recv() {
                Ok(message) if message.is_empty() => {
                    self.decoder = ServerCmdDecoder::new(&NETQUAKE);
                    self.told.clear();
                    self.done = false;
                    self.levels += 1;
                }
                Ok(message) => {
                    let mut cmds = Vec::new();
                    self.decoder.decode_all(&message, &mut cmds).unwrap();
                    for cmd in &cmds {
                        match cmd {
                            ServerCmd::SignOnStage { stage: SignOnStage::Prespawn } => {
                                self.string("prespawn")
                            }
                            ServerCmd::SignOnStage { stage: SignOnStage::ClientInfo } => {
                                self.string("name \"somebody\"\n");
                                self.string("spawn");
                            }
                            ServerCmd::SignOnStage { stage: SignOnStage::Begin } => {
                                self.string("begin")
                            }
                            ServerCmd::SignOnStage { stage: SignOnStage::Done } => self.done = true,
                            _ => {}
                        }
                    }
                    self.told.extend(cmds);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.gone = true;
                    return;
                }
            }
        }
    }

    /// The edict that it sees through.
    fn view(&self) -> Option<u16> {
        self.told.iter().rev().find_map(|cmd| match cmd {
            ServerCmd::SetView { ent_id } => Some(*ent_id as u16),
            _ => None,
        })
    }
}

/// Runs the server until `ready`, giving the lines time to carry what is said.
fn until(
    app: &mut TestApp,
    players: &mut [&mut Player],
    what: &str,
    mut ready: impl FnMut(&TestApp, &[&mut Player]) -> bool,
) {
    for _ in 0..400 {
        app.update();
        thread::sleep(Duration::from_millis(5));
        players.iter_mut().for_each(|player| player.listen());
        if ready(app, players) {
            return;
        }
    }
    panic!("never: {what}");
}

fn load(app: &mut TestApp, cmd: &str, map: &str) {
    app.run_cmd(cmd);
    let path = format!("maps/{map}.bsp");
    for _ in 0..MAX_LOAD_FRAMES {
        app.update();
        if parity::map_path(app.server_world()) == Some(path.as_str()) {
            return;
        }
    }
    panic!("{map} did not load");
}

fn there(app: &TestApp, edict: u16) -> bool {
    parity::edict_angles(app.server_world(), edict).is_some()
}

#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn players_come_and_go_over_a_line() {
    let mut app = build_app(quake_dir());
    let door = Door::open("127.0.0.1:0", Some("key".into())).unwrap();
    let address = format!("ws://{}/key", door.address());
    let_in_remote_clients(app.main_mut(), door, 0);
    app.run_cmd("deathmatch 1");

    // One is there before the level, one comes in the middle of it.
    let mut a = Player::call(&address);
    load(&mut app, "map start", "start");
    until(&mut app, &mut [&mut a], "the first is in", |_, p| p[0].done);
    for _ in 0..40 {
        app.update();
    }
    let mut b = Player::call(&address);
    until(&mut app, &mut [&mut a, &mut b], "the second is in", |_, p| p[1].done);
    assert_eq!((a.view(), b.view()), (Some(1), Some(2)));
    assert!(there(&app, 1) && there(&app, 2));
    let named = |p: &Player, id| {
        p.told
            .iter()
            .any(|cmd| matches!(cmd, ServerCmd::UpdateName { player_id, .. } if *player_id == id))
    };
    assert!(named(&b, 0), "who comes later is told who is there");

    // It moves only itself.
    let still = parity::edict_origin(app.server_world_mut(), 1).unwrap();
    let from = parity::edict_origin(app.server_world_mut(), 2).unwrap();
    for _ in 0..10 {
        b.say(ClientCmd::Move {
            delta_time: TICK,
            angles: QAngles { pitch_deg: 0., yaw_deg: 90., roll_deg: 0. },
            fwd_move: 200,
            side_move: 0,
            up_move: 0,
            button_flags: ButtonFlags::empty(),
            impulse: 0,
        });
        until(&mut app, &mut [&mut a, &mut b], "a tick", |_, _| true);
    }
    let moved = parity::edict_origin(app.server_world_mut(), 2).unwrap().distance(from);
    assert!(moved > 20., "{moved}");
    assert!(parity::edict_origin(app.server_world_mut(), 1).unwrap().distance(still) < 5.);

    // Nobody runs the server's commands from outside, or gets a second body.
    for cmd in ["map e1m1", "quit", "begin"] {
        b.string(cmd);
    }
    until(&mut app, &mut [&mut a, &mut b], "a tick", |_, _| true);
    for _ in 0..20 {
        app.update();
    }
    assert_eq!(parity::map_path(app.server_world()), Some("maps/start.bsp"));
    assert!(parity::pending_map_path(app.server_world()).is_none() && !there(&app, 3));

    // The first leaves, and the next one gets its place while the other plays on.
    drop(a);
    until(&mut app, &mut [&mut b], "the first is gone", |app, _| !there(app, 1));
    let mut c = Player::call(&address);
    until(&mut app, &mut [&mut b, &mut c], "somebody else is in", |_, p| p[1].done);
    assert_eq!((c.view(), b.view(), b.gone), (Some(1), Some(2), false));

    // Everybody goes along to the next level, which can be the same one again.
    app.run_cmd("changelevel start");
    until(&mut app, &mut [&mut b, &mut c], "both are in the next level", |_, p| {
        p.iter().all(|p| p.levels == 2 && p.done)
    });
    assert_eq!((c.view(), b.view()), (Some(1), Some(2)));
}
