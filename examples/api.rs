//! The game without a screen, played by whoever writes JSON to it: a request on each line of
//! stdin, an answer on each line of stdout.
//!
//! ```text
//! {"map": "lq_e1m1", "skill": 1}                                      start a level
//! {"map": "lqdm1",  "players": 2, "deathmatch": true}                  for several players
//! {"act": {"yaw": 90, "pitch": 0, "fwd": 320, "attack": true}, "ticks": 2}
//!     do this for so many ticks; also "side", "up", "jump", "impulse" (1 to 8 pick a weapon). A
//!     list of them is one for each player, all in the same ticks
//! {"trace": [[[x,y,z],[x,y,z]], ...], "hull": "point", "solid": "world"}
//!     how far each move gets, 0 to 1, where it ends and whether it began in a wall. Without
//!     "hull" it is the player who moves, without "solid" doors and monsters are in the way too
//! {"contents": [[x,y,z], ...]}
//!     what is there: -1 air, -2 wall, -3 water, -4 slime, -5 lava
//! {"edicts": true}                                                    all there is in the level
//! ```
//!
//! The first three answer with the players and what each was told since the last answer. A tick is
//! 50 ms of the game and takes as long as it takes: the game waits for whoever plays.
//!
//! `cargo run --example api -- /path/to/id1`

use std::io::{BufRead, Write};

use bevy::{ecs::message::MessageCursor, prelude::*};
use seismon::{
    common::net::{
        ButtonFlags, ClientCmd, ClientMessage, ClientPayload, MessageKind, NETQUAKE, QAngles,
        ServerCmd, ServerCmdDecoder, ServerMessage, SignOnStage,
    },
    headless::{DEFAULT_TICK, HeadlessConfig, HeadlessServer},
    physics::phys::CollideKind,
    server::{ServerCtx, parity, world::ServerEnts},
};
use serde_json::{Map, Value, json};

/// Give up if a level hasn't loaded after this many updates.
const MAX_LOAD_FRAMES: usize = 10_000;

/// The box around a player.
const HULL: (Vec3, Vec3) = (Vec3::new(-16., -16., -24.), Vec3::new(16., 16., 32.));

const OF_PLAYER: &[&str] = &[
    "origin",
    "velocity",
    "v_angle",
    "view_ofs",
    "health",
    "armorvalue",
    "currentammo",
    "ammo_shells",
    "ammo_nails",
    "ammo_rockets",
    "ammo_cells",
    "weapon",
    "items",
    "deadflag",
    "flags",
    "waterlevel",
    "frags",
    "netname",
];
const OF_ALL: &[&str] = &[
    "classname",
    "origin",
    "velocity",
    "absmin",
    "absmax",
    "health",
    "solid",
    "model",
    "target",
    "targetname",
    "deadflag",
    "owner",
    "touch",
    "nextthink",
    "view_ofs",
    "spawnflags",
    "message",
];

/// A field as `parity` writes it: a number, a vector, a string or something else.
fn value(text: &str) -> Value {
    if let Some(s) = text.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return json!(s);
    }
    if let Some(v) = text.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return v.split(',').map(|c| json!(c.trim().parse::<f32>().unwrap_or(0.))).collect();
    }
    text.parse::<f32>().map_or_else(|_| json!(text), |v| json!(v))
}

fn num(v: &Value) -> f32 {
    v.as_f64().unwrap_or(0.) as f32
}

/// These fields of everything in the level, or of the player alone.
fn edicts(
    app: &HeadlessServer,
    names: &[&str],
    only: Option<std::ops::RangeInclusive<u16>>,
) -> Vec<Value> {
    let Some(all) = parity::snapshot(app.server_world()) else { return Vec::new() };
    let of = |(edict, fields): &(u16, Vec<(String, String)>)| {
        let mut out = Map::from_iter([("edict".to_owned(), json!(edict))]);
        let named = fields.iter().filter(|(name, _)| names.contains(&name.as_str()));
        out.extend(named.map(|(name, text)| (name.clone(), value(text))));
        Value::Object(out)
    };
    all.edicts
        .iter()
        .filter(|(edict, _)| only.as_ref().is_none_or(|o| o.contains(edict)))
        .map(of)
        .collect()
}

fn send(app: &mut HeadlessServer, client_id: usize, cmd: ClientCmd) {
    app.server_world_mut().write_message(ClientMessage {
        client_id,
        kind: MessageKind::Reliable,
        payload: ClientPayload::Structured([cmd].into()),
    });
}

/// What the server says to one player, and what of it was not told yet.
struct Ear {
    decoder: ServerCmdDecoder,
    events: Vec<Value>,
}

struct Game {
    app: HeadlessServer,
    /// How far the server's messages were read.
    cursor: Option<MessageCursor<ServerMessage>>,
    ears: Vec<Ear>,
    players: usize,
    /// Whether a level has started that nobody has entered yet.
    started: bool,
}

impl Game {
    fn load(&mut self, map: &str) -> Result<(), String> {
        self.app.run_cmd(&format!("map {map}"));
        self.sign_on(map)
    }

    /// Waits for a level and enters it.
    fn sign_on(&mut self, map: &str) -> Result<(), String> {
        let path = format!("maps/{map}.bsp");
        let messages = |app: &HeadlessServer, cursor: &mut MessageCursor<ServerMessage>| {
            cursor.read(app.server_world().resource::<Messages<ServerMessage>>()).count()
        };
        let mut cursor = self.app.server_world().resource::<Messages<ServerMessage>>().get_cursor();
        messages(&self.app, &mut cursor);
        for frame in 0.. {
            if frame == MAX_LOAD_FRAMES {
                return Err(format!("{map} did not load"));
            }
            self.app.update();
            let there = parity::map_path(self.app.server_world()) == Some(path.as_str());
            if messages(&self.app, &mut cursor) > 0 && there {
                break;
            }
        }
        self.cursor = Some(cursor);
        let protocol = parity::protocol(self.app.server_world()).unwrap_or(&NETQUAKE);
        self.ears = (0..self.players)
            .map(|_| Ear { decoder: ServerCmdDecoder::new(protocol), events: Vec::new() })
            .collect();
        self.enter();
        Ok(())
    }

    /// Every player enters the level that has started.
    fn enter(&mut self) {
        self.started = false;
        for player in 0..self.players {
            for cmd in ["prespawn", "spawn", "begin"] {
                send(&mut self.app, player, ClientCmd::StringCmd { cmd: cmd.to_owned().into() });
                self.update();
            }
        }
    }

    /// One tick, and what the server said in it.
    fn update(&mut self) {
        self.app.update();
        let Some(cursor) = &mut self.cursor else { return };
        let messages = self.app.server_world().resource::<Messages<ServerMessage>>();
        for message in cursor.read(messages) {
            let Some(ear) = self.ears.get_mut(message.client_id) else { continue };
            let mut cmds = Vec::new();
            message.payload.decode_into(&mut ear.decoder, &mut cmds);
            for cmd in cmds {
                let text = |raw: &[u8]| String::from_utf8_lossy(raw).trim().to_owned();
                ear.events.extend(match &cmd {
                    // Only sent when a level starts, e.g. because somebody has left the last one.
                    ServerCmd::SignOnStage { stage: SignOnStage::Prespawn } => {
                        self.started = true;
                        None
                    }
                    ServerCmd::Print { text: t } => Some(json!({"print": text(&t.raw)})),
                    ServerCmd::CenterPrint { text: t } => Some(json!({"message": text(&t.raw)})),
                    ServerCmd::KilledMonster => Some(json!("killed a monster")),
                    ServerCmd::FoundSecret => Some(json!("found a secret")),
                    ServerCmd::Intermission => Some(json!("level finished")),
                    _ => None,
                });
            }
        }
    }

    fn act(&mut self, acts: &[Value], ticks: u64) {
        for tick in 0..ticks {
            for (player, act) in acts.iter().enumerate().take(self.players) {
                self.act_one(player, act, tick);
            }
            self.update();
            if self.started {
                self.enter();
            }
        }
    }

    fn act_one(&mut self, player: usize, act: &Value, tick: u64) {
        let number = |name: &str| act[name].as_f64().unwrap_or(0.);
        let held = |name: &str, flag| {
            if act[name].as_bool() == Some(true) { flag } else { ButtonFlags::empty() }
        };
        let cmd = ClientCmd::Move {
            delta_time: DEFAULT_TICK,
            angles: QAngles {
                pitch_deg: number("pitch") as f32,
                yaw_deg: number("yaw") as f32,
                roll_deg: 0.,
            },
            fwd_move: number("fwd") as i32,
            side_move: number("side") as i32,
            up_move: number("up") as i32,
            button_flags: held("attack", ButtonFlags::ATTACK) | held("jump", ButtonFlags::JUMP),
            impulse: if tick == 0 { number("impulse") as u32 } else { 0 },
        };
        send(&mut self.app, player, cmd);
    }

    fn state(&mut self) -> Value {
        let world = self.app.server_world();
        let name = |path: Option<&str>| {
            path.map(|p| p.trim_start_matches("maps/").trim_end_matches(".bsp").to_owned())
        };
        let (map, next) = (name(parity::map_path(world)), name(parity::pending_map_path(world)));
        let time =
            map.is_some().then(|| ServerCtx::new(self.app.server_world_mut()).time().as_secs_f32());
        let mut players = edicts(&self.app, OF_PLAYER, Some(1..=self.players as u16));
        for (player, ear) in players.iter_mut().zip(&mut self.ears) {
            player["events"] = std::mem::take(&mut ear.events).into();
        }
        json!({"map": map, "next": next, "time": time, "players": players})
    }

    fn trace(&mut self, request: &Value) -> Result<Value, String> {
        let point = |v: &Value| {
            let c = |i: usize| v[i].as_f64().map(|c| c as f32).ok_or("a point is three numbers");
            Ok::<_, &str>(Vec3::new(c(0)?, c(1)?, c(2)?))
        };
        let (min, max) = if request["hull"] == "point" { (Vec3::ZERO, Vec3::ZERO) } else { HULL };
        let world_only = request["solid"] == "world";
        let ctx = ServerCtx::new(self.app.server_world_mut());
        let player = request["player"].as_u64().unwrap_or(0) as usize;
        let player = ctx.client(player).and_then(|c| c.entity()).ok_or("nobody plays")?;
        let one = |move_: &Value| {
            let (from, to) = (point(&move_[0])?, point(&move_[1])?);
            let trace = if world_only {
                ctx.collision()
                    .trace(&ServerEnts, ctx.world, from, min, max, to)
                    .map_err(|e| e.to_string())?
            } else {
                ctx.trace_entity_move(player, from, min, max, to, CollideKind::Normal)
                    .map_err(|e| e.to_string())?
                    .0
            };
            let end = trace.end_point();
            Ok::<_, String>(json!([trace.ratio(), [end.x, end.y, end.z], trace.start_solid()]))
        };
        request["trace"].as_array().ok_or("\"trace\" is a list of moves")?.iter().map(one).collect()
    }

    fn answer(&mut self, line: &str) -> Result<Value, String> {
        let request: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if let Some(map) = request["map"].as_str() {
            if !map.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err("a map is letters, digits and _".into());
            }
            if let Some(skill) = request["skill"].as_u64().filter(|s| *s < 4) {
                self.app.run_cmd(&format!("skill {skill}"));
            }
            self.players = request["players"].as_u64().map_or(1, |n| n.clamp(1, 8) as usize);
            self.app.run_cmd(&format!("deathmatch {}", u8::from(request["deathmatch"] == true)));
            self.load(map)?;
        } else if request["trace"].is_array() {
            return self.trace(&request);
        } else if let Some(points) = request["contents"].as_array() {
            let ctx = ServerCtx::new(self.app.server_world_mut());
            ctx.client(0).ok_or("nobody plays")?;
            let at = |p: &Value| Vec3::new(num(&p[0]), num(&p[1]), num(&p[2]));
            return Ok(points
                .iter()
                .map(|p| json!(ctx.point_contents_raw(at(p)) as i32))
                .collect());
        } else if request["edicts"] == true {
            return Ok(edicts(&self.app, OF_ALL, None).into());
        } else if request["act"].is_object() || request["act"].is_array() {
            if self.cursor.is_none() {
                return Err("no level yet".into());
            }
            let one = std::slice::from_ref(&request["act"]);
            let acts = request["act"].as_array().map_or(one, Vec::as_slice);
            self.act(acts, request["ticks"].as_u64().unwrap_or(1).min(200));
        } else {
            return Err("one of map, act, trace, contents or edicts".into());
        }
        Ok(self.state())
    }
}

fn main() {
    let dir = std::env::args().nth(1).expect("the path of the id1 directory");
    let app = HeadlessServer::new(HeadlessConfig::new([dir.into()]));
    let mut game = Game { app, cursor: None, ears: Vec::new(), players: 1, started: false };
    let mut out = std::io::stdout().lock();
    for line in
        std::io::stdin().lock().lines().map_while(Result::ok).filter(|l| !l.trim().is_empty())
    {
        let answer = game.answer(&line).unwrap_or_else(|e| json!({"error": e}));
        writeln!(out, "{answer}").and_then(|()| out.flush()).expect("whoever plays is gone");
    }
}
