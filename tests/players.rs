//! Several clients on one server.
//!
//! Needs game data, see [`common::quake_dir`], so it's ignored by default:
//! `SEISMON_QUAKE_DIR=/path/to/id1 cargo test --test players -- --ignored`.

mod common;

use std::collections::HashMap;

use bevy::prelude::*;
use common::{MAX_LOAD_FRAMES, MessageDecoder, TestApp, build_app, quake_dir};
use seismon::{
    common::net::{
        ClientCmd, ClientMessage, ClientPayload, MessageKind, ServerCmd, ServerMessage, SignOnStage,
    },
    server::parity,
};

struct Heard {
    client_id: usize,
    cmds: Vec<ServerCmd>,
}

/// Has a client say `cmd`, and returns what the server sent in that update.
fn say(app: &mut TestApp, client_id: usize, cmd: &str) -> Vec<Heard> {
    app.server_world_mut().write_message(ClientMessage {
        client_id,
        kind: MessageKind::Reliable,
        payload: ClientPayload::Structured(
            [ClientCmd::StringCmd { cmd: cmd.to_owned().into() }].into(),
        ),
    });
    let mut cursor = app.server_world().resource::<Messages<ServerMessage>>().get_cursor_current();
    app.update();
    let mut decoder = MessageDecoder::new(app);
    cursor
        .read(app.server_world().resource::<Messages<ServerMessage>>())
        .map(|msg| Heard { client_id: msg.client_id, cmds: decoder.decode([msg]) })
        .collect()
}

fn start(map: &str) -> TestApp {
    let mut app = build_app(quake_dir());
    app.run_cmd(&format!("map {map}"));
    let path = format!("maps/{map}.bsp");
    for _ in 0..MAX_LOAD_FRAMES {
        app.update();
        if parity::map_path(app.server_world()) == Some(path.as_str()) {
            app.update();
            return app;
        }
    }
    panic!("{map} did not load");
}

fn stages(heard: &[Heard]) -> Vec<(usize, SignOnStage)> {
    heard
        .iter()
        .flat_map(|h| {
            h.cmds.iter().filter_map(|cmd| match cmd {
                ServerCmd::SignOnStage { stage } => Some((h.client_id, *stage)),
                _ => None,
            })
        })
        .collect()
}

/// The baselines a client was sent, by entity.
fn baselines(heard: &[Heard], client_id: usize) -> HashMap<u16, String> {
    heard
        .iter()
        .filter(|h| h.client_id == client_id)
        .flat_map(|h| &h.cmds)
        .filter_map(|cmd| match cmd {
            ServerCmd::SpawnBaseline { ent_id, .. } => Some((*ent_id as u16, format!("{cmd:?}"))),
            _ => None,
        })
        .collect()
}

#[test]
#[ignore = "needs the Quake data, see the module docs"]
fn second_player_joins_a_running_game() {
    let mut app = start("start");
    let mut first = Vec::new();
    for cmd in ["prespawn", "spawn", "begin"] {
        first.extend(say(&mut app, 0, cmd));
    }
    assert!(stages(&first).contains(&(0, SignOnStage::Done)));

    // Long enough for something in the level to have changed since the first player's baselines.
    for _ in 0..40 {
        first.extend(say(&mut app, 0, ""));
    }

    let mut second = Vec::new();
    for cmd in ["prespawn", "spawn", "begin"] {
        let heard = say(&mut app, 1, cmd);
        let answered = stages(&heard);
        assert!(!answered.is_empty(), "no answer to `{cmd}`");
        assert!(answered.iter().all(|(client, _)| *client == 1), "`{cmd}`: {answered:?}");
        second.extend(heard);
    }

    let players = parity::snapshot(app.server_world()).unwrap().edicts;
    assert!(players.iter().any(|(edict, _)| *edict == 1));
    assert!(players.iter().any(|(edict, _)| *edict == 2));

    // Updates are relative to a baseline that is stored once, so everybody has to have the same.
    let (first, second) = (baselines(&first, 0), baselines(&second, 1));
    assert!(!second.is_empty());
    let shared = second.iter().filter(|(ent, _)| first.contains_key(ent)).collect::<Vec<_>>();
    assert!(!shared.is_empty());
    for (ent, baseline) in shared {
        assert_eq!(first[ent], *baseline, "entity {ent}");
    }
}
