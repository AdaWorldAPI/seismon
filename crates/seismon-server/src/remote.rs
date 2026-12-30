//! Clients on other machines, over a [`Line`] each.
//!
//! The rest of the server only sees [`ClientMessage`]s and [`ServerMessage`]s, as for a client in
//! the same process. The differences are here: somebody can come and go in the middle of a level,
//! and isn't trusted.

use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy_mod_commands::{Cmd, CmdName};
use crossbeam_channel::TryRecvError;
use snafu::Report;

use super::{
    Client, MAX_CLIENTS, PendingLevel, ServerCtx, ServerEvent, Session, SessionPersistent,
    current_protocol, is_sign_on_cmd, systems,
};
use seismon_core::net::{
    ClientCmd, ClientMessage, ClientPayload, MessageKind, ServerCmd, ServerMessage, ServerPayload,
    line::{Door, Line},
};

/// The most messages that are taken from one client each update. The rest waits.
const AT_ONCE: usize = 64;

/// The longest string command that a client may send. The longest it needs is its name.
const LONGEST_CMD: usize = 64;

#[derive(Resource)]
struct RemoteClients {
    door: Door,
    first_slot: usize,
    lines: BTreeMap<usize, Line>,
}

/// Lets clients in through `door`, into the free slots from `first_slot` on. The slots before that
/// are for clients in the same process.
///
/// Somebody who comes while every slot is taken is sent away.
pub fn let_in_remote_clients(server: &mut SubApp, door: Door, first_slot: usize) {
    server
        .insert_resource(RemoteClients { door, first_slot, lines: BTreeMap::new() })
        .add_systems(
            RunFixedMainLoop,
            receive
                .in_set(RunFixedMainLoopSystems::BeforeFixedMainLoop)
                .before(systems::queue_client_messages),
        )
        .add_systems(Last, send);
}

fn receive(world: &mut World) {
    world.resource_scope(|world, mut remote: Mut<RemoteClients>| {
        let RemoteClients { door, first_slot, lines } = &mut *remote;

        while let Some(line) = door.arrival() {
            let Some(slot) = (*first_slot..MAX_CLIENTS).find(|slot| !lines.contains_key(slot))
            else {
                continue;
            };
            lines.insert(slot, line);
            // If a level is still loading, `sign_on_all` comes once it has.
            sign_on(world, lines, slot);
        }

        let protocol = current_protocol(world);
        let mut gone = Vec::new();
        for (&slot, line) in lines.iter() {
            for _ in 0..AT_ONCE {
                match line.recv() {
                    Ok(message) => {
                        let cmds = ClientPayload::Encoded(message.into()).decode(protocol, false);
                        let cmds = cmds.into_iter().filter(allowed).collect::<Vec<_>>();
                        world.write_message(ClientMessage {
                            client_id: slot,
                            kind: MessageKind::Reliable,
                            payload: ClientPayload::Structured(cmds.into()),
                        });
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        gone.push(slot);
                        break;
                    }
                }
            }
        }
        for slot in gone {
            lines.remove(&slot);
            leave(world, slot);
        }
    });
}

/// Whether a client on another machine may send `cmd`. A client in the same process can run any
/// command of the server; this one may only sign on and move.
fn allowed(cmd: &ClientCmd) -> bool {
    match cmd {
        ClientCmd::Move { angles, .. } => angles.to_array().iter().all(|angle| angle.is_finite()),
        ClientCmd::StringCmd { cmd } => {
            cmd.len() <= LONGEST_CMD
                && Cmd::parse_many(cmd).is_ok_and(|cmds| {
                    cmds.into_iter().all(|Cmd(CmdName { name, trigger }, _)| {
                        trigger.is_none() && is_sign_on_cmd(&name)
                    })
                })
        }
        _ => false,
    }
}

/// Sends the client in `slot` what it needs to enter the level, if one is running.
fn sign_on(world: &mut World, lines: &BTreeMap<usize, Line>, slot: usize) {
    if world.get_resource::<Session>().is_none_or(Session::loading) {
        return;
    }
    let Some(line) = lines.get(&slot) else { return };
    line.send(Vec::new());
    let mut packet = systems::sign_on_packet(world);
    // Like `Host_Spawn_f`, tell the client who is here already.
    let session = world.resource::<Session>();
    for (slot, client) in session.persist.client_slots.connected_clients() {
        if let Some(client) = world.get::<Client>(client) {
            packet.push(ServerCmd::UpdateName {
                player_id: slot as _,
                new_name: client.name.clone(),
            });
        }
    }
    line.send(packet.to_bytes(current_protocol(world)));
}

/// Whether the client in `slot` is on another machine.
pub(super) fn is_remote(world: &World, slot: usize) -> bool {
    world.get_resource::<RemoteClients>().is_some_and(|remote| remote.lines.contains_key(&slot))
}

/// Has every client on another machine sign on to the level that just started.
pub(super) fn sign_on_all(world: &mut World) {
    if !world.contains_resource::<RemoteClients>() {
        return;
    }
    world.resource_scope(|world, remote: Mut<RemoteClients>| {
        for &slot in remote.lines.keys() {
            sign_on(world, &remote.lines, slot);
        }
    });
}

/// Frees the slot of a client that is gone. Equivalent to `SV_DropClient`.
fn leave(world: &mut World, slot: usize) {
    if world.contains_resource::<Session>() {
        let player = ServerCtx::new(world).client(slot).and_then(Client::entity);
        if let Some(player) = player
            && let Err(e) = remove_player(&mut ServerCtx::new(world), player)
        {
            error!("client {slot}: failed to leave: {}", Report::from_error(e));
        }
        world.resource_scope(|world, mut session: Mut<Session>| {
            vacate(world, &mut session.persist, slot);
        });
        let mut ctx = ServerCtx::new(world);
        ctx.level_mut()
            .broadcast
            .push(ServerCmd::UpdateName { player_id: slot as _, new_name: "".into() });
    }
    if world.contains_resource::<PendingLevel>() {
        world.resource_scope(|world, mut pending: Mut<PendingLevel>| {
            if let Some(persist) = &mut pending.persist {
                vacate(world, persist, slot);
            }
        });
    }
}

fn remove_player(ctx: &mut ServerCtx, player: Entity) -> Result<(), super::error::ServerError> {
    let (worldspawn, time) = (ctx.worldspawn(), ctx.time().as_secs_f32());
    let mut globals = ctx.globals_mut();
    globals.self_ = player;
    globals.world = worldspawn;
    globals.time = time;
    let client_disconnect = globals.client_disconnect.clone();
    let called = ctx.call(client_disconnect);
    ctx.level_mut().frame_client_messages.remove(&player);
    ctx.free(player)?;
    called.map(|_| ())
}

fn vacate(world: &mut World, persist: &mut SessionPersistent, slot: usize) {
    if let Some(client) = persist.client_slots.vacate(slot) {
        world.despawn(client);
    }
}

/// Sends the server's messages to the clients on other machines.
fn send(
    remote: Res<RemoteClients>,
    mut messages: MessageReader<ServerMessage>,
    mut events: MessageReader<ServerEvent>,
) {
    // Messages of the level before aren't for the one that has started since.
    if events.read().any(|event| matches!(event, ServerEvent::LevelStarted { .. })) {
        messages.clear();
        return;
    }
    for ServerMessage { client_id, payload, .. } in messages.read() {
        if let Some(line) = remote.lines.get(client_id) {
            line.send(match payload {
                ServerPayload::Structured { protocol, buf } => buf.to_bytes(*protocol),
                ServerPayload::Encoded(bytes) => bytes.to_vec(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use seismon_core::net::{ButtonFlags, QAngles};

    use super::*;

    #[test]
    fn a_remote_client_may_only_sign_on_and_move() {
        let say = |cmd: &str| allowed(&ClientCmd::StringCmd { cmd: cmd.to_owned().into() });
        for cmd in ["prespawn", "name \"somebody\"\n", "color 1 2", "spawn", "begin"] {
            assert!(say(cmd), "{cmd}");
        }
        for cmd in ["map start", "quit", "name a; map start", "+begin", "sv_gravity 0", "exec a"] {
            assert!(!say(cmd), "{cmd}");
        }
        assert!(!say(&format!("name {}", "a".repeat(LONGEST_CMD))));

        let turn = |yaw_deg| {
            allowed(&ClientCmd::Move {
                delta_time: Duration::ZERO,
                angles: QAngles { pitch_deg: 0., yaw_deg, roll_deg: 0. },
                fwd_move: 0,
                side_move: 0,
                up_move: 0,
                button_flags: ButtonFlags::empty(),
                impulse: 0,
            })
        };
        assert!(turn(90.) && !turn(f32::NAN));
    }
}
