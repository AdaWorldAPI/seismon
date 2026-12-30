//! A computer player for levels made for several players. It knows only what a person would: what
//! is before its eyes, a moment later, and it aims with an error.
//!
//! While nobody is in sight it fetches whatever helps most for the time it takes to walk there.
//!
//! How its weapons shoot it learns by itself, see [`Shots`], and aims where somebody will be when the
//! shot gets there.
//!
//! Somebody else can decide what it is after, see [`Want`]. How it walks and aims stays its own.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque},
};

use crate::shots::Shots;
use bevy::prelude::*;
use seismon::{
    common::net::{ButtonFlags, ClientCmd, QAngles},
    physics::phys::CollideKind,
    qc::QcValue,
    server::{ServerCtx, parity, world::ServerEnts},
};

/// How fast a player runs, and the highest step it walks up without a jump.
const RUN: f32 = 320.;
const STEP: f32 = 18.;
/// How high it gets with a jump.
const JUMP: f32 = 42.;

/// How far apart the spots are that it knows.
const CELL: f32 = 24.;
const MOST_SPOTS: usize = 60_000;

/// The box around a player.
const HULL: (Vec3, Vec3) = (Vec3::new(-16., -16., -24.), Vec3::new(16., 16., 32.));

/// How long it takes to notice somebody, in seconds, and to turn, in degrees a second.
const NOTICE: f32 = 0.3;
const TURN: f32 = 360.;
/// How far it aims off, in degrees.
const MISS: f32 = 6.;
/// From what somebody did in the last so many seconds it takes how they go on, and for how long it
/// has to see them for that.
const PACE: f32 = 0.2;
const PACE_FROM: f32 = 0.1;
/// Shots that hurt at least so far from where they end are aimed at the ground.
const BLAST: f32 = 60.;
/// How things that are shot move: flying, or bouncing (`MOVETYPE_FLYMISSILE`, `MOVETYPE_BOUNCE`).
const SHOT: [f32; 2] = [9., 10.];
/// For so long it has to hold a weapon for a shot to be of it, in seconds. With the last nail the
/// game changes to another one at once.
const HOLDS: f32 = 0.25;
/// For how long after shooting it watches its shots, in seconds.
const WATCHES: f32 = 5.;

/// How far to either side it sees, in degrees.
const SIGHT: f32 = 55.;

/// How much a point of health, a better weapon and a shell raise the chance to win a fight, from
/// 275 fights between two of these.
const PER_HEALTH: f32 = 1.08 / 52.;
const PER_RANK: f32 = 0.64 / 2.5;
const PER_AMMO: f32 = 0.65 / 188.;

/// Class, item bit, and how good it is. The shotgun, which everybody has, is 1.
const WEAPONS: [(&str, u32, f32); 6] = [
    ("weapon_supershotgun", 2, 3.),
    ("weapon_nailgun", 4, 2.),
    ("weapon_supernailgun", 8, 4.),
    ("weapon_grenadelauncher", 16, 4.),
    ("weapon_rocketlauncher", 32, 5.),
    ("weapon_lightning", 64, 5.),
];

/// Item bits of what armor it wears, and the share of the damage that this takes.
const ARMORS: [(u32, f32); 3] = [(8192, 0.3), (16384, 0.6), (32768, 0.8)];

/// The most of each kind of ammo that a player can carry, in the order of [`Player::ammo`].
const MOST_AMMO: [f32; 4] = [100., 200., 100., 100.];

type Key = (i32, i32, i32);

fn key(p: Vec3) -> Key {
    ((p.x / CELL).round() as i32, (p.y / CELL).round() as i32, (p.z / 20.).round() as i32)
}

struct Trace {
    ratio: f32,
    end: Vec3,
    start_solid: bool,
}

/// How far a player, or a point, gets if only the level itself is in the way.
fn trace(ctx: &ServerCtx, from: Vec3, to: Vec3, point: bool) -> Trace {
    let (min, max) = if point { (Vec3::ZERO, Vec3::ZERO) } else { HULL };
    match ctx.collision().trace(&ServerEnts, ctx.world, from, min, max, to) {
        Ok(t) => Trace { ratio: t.ratio(), end: t.end_point(), start_solid: t.start_solid() },
        Err(_) => Trace { ratio: 0., end: from, start_solid: true },
    }
}

/// How far `player` gets with everything in the way.
fn trace_all(ctx: &ServerCtx, player: Entity, from: Vec3, to: Vec3) -> Option<Trace> {
    let (t, _) =
        ctx.trace_entity_move(player, from, HULL.0, HULL.1, to, CollideKind::Normal).ok()?;
    Some(Trace { ratio: t.ratio(), end: t.end_point(), start_solid: t.start_solid() })
}

/// Slime and lava.
fn burns(ctx: &ServerCtx, p: Vec3) -> bool {
    matches!(ctx.point_contents_raw(p) as i32, -4 | -5)
}

/// Where one can walk: spots a cell apart, found from where players start.
#[derive(Default)]
struct Way {
    at: BTreeMap<Key, Vec3>,
    next: BTreeMap<Key, Vec<(Key, f32)>>,
}

impl Way {
    fn grow(&mut self, ctx: &ServerCtx, player: Entity, start: Vec3) {
        let floor = trace(ctx, start, start - Vec3::Z * 300., false);
        if floor.start_solid || floor.ratio >= 1. || self.at.contains_key(&key(floor.end)) {
            return;
        }
        self.at.insert(key(floor.end), floor.end);
        let mut edge = vec![key(floor.end)];
        while let Some(from) = edge.pop() {
            if self.at.len() >= MOST_SPOTS {
                return;
            }
            let here = self.at[&from];
            for side in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y] {
                let found = [STEP, JUMP].into_iter().find_map(|rise| {
                    let up = trace(ctx, here, here + Vec3::Z * rise, false).end;
                    let over = trace(ctx, up, up + side * CELL, false);
                    if over.ratio < 1. {
                        return None;
                    }
                    let below = over.end - Vec3::Z * (rise + 1400.);
                    let level = trace(ctx, over.end, below, false);
                    // A bridge is no part of the level, but one can stand on it. Inside of a
                    // shut door only the level counts.
                    let down = trace_all(ctx, player, over.end, below)
                        .filter(|t| !t.start_solid && t.ratio < 1. && t.end.z > level.end.z + 1.)
                        .unwrap_or(level);
                    Some((rise, down))
                });
                let Some((rise, down)) = found else { continue };
                let bad = burns(ctx, down.end) || burns(ctx, down.end - Vec3::Z * 18.);
                if down.start_solid || down.ratio >= 1. || bad {
                    continue;
                }
                let to = key(down.end);
                self.at.entry(to).or_insert_with(|| {
                    edge.push(to);
                    down.end
                });
                let fall = here.z - down.end.z;
                let hurts = (fall - 40.).max(0.) * if fall < 260. { 0.5 } else { 3. };
                let jump = if rise > STEP { 60. } else { 0. };
                self.next.entry(from).or_default().push((to, CELL + hurts + jump));
            }
        }
    }

    /// The spot nearest to `p` if it is within `most`.
    fn near(&self, p: Vec3, most: f32) -> Option<Key> {
        let (far, spot) = self
            .at
            .iter()
            .map(|(k, at)| (at.distance_squared(p), *k))
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
        (far <= most * most).then_some(spot)
    }

    /// The shortest ways from `start`: how far each spot is, and the one before it.
    fn all(&self, start: Key, most: f32) -> (BTreeMap<Key, f32>, BTreeMap<Key, Key>) {
        let (mut cost, mut from) = (BTreeMap::from([(start, 0.)]), BTreeMap::new());
        let mut edge = BinaryHeap::from([(Reverse(0u32), start)]);
        while let Some((Reverse(far), spot)) = edge.pop() {
            let so_far = cost[&spot];
            if (so_far * 16.) as u32 != far || so_far > most {
                continue;
            }
            for &(to, more) in self.next.get(&spot).into_iter().flatten() {
                let total = so_far + more;
                if cost.get(&to).is_none_or(|known| total < *known) {
                    cost.insert(to, total);
                    from.insert(to, spot);
                    edge.push((Reverse((total * 16.) as u32), to));
                }
            }
        }
        (cost, from)
    }

    fn back(&self, from: &BTreeMap<Key, Key>, goal: Key) -> Vec<Vec3> {
        let mut spots = vec![goal];
        while let Some(before) = from.get(&spots[spots.len() - 1]) {
            spots.push(*before);
        }
        spots.iter().rev().map(|k| self.at[k]).collect()
    }
}

/// What can be known of a player.
#[derive(Debug, Clone, Copy)]
pub struct Player {
    pub origin: Vec3,
    pub health: f32,
    pub armor: f32,
    pub items: u32,
    pub frags: f32,
    eyes: Vec3,
    weapon: u32,
    ammo: [f32; 4],
}

fn number(world: &World, edict: u16, field: &str) -> f32 {
    match parity::edict_field(world, edict, field) {
        Ok(QcValue::Float(v)) => v,
        _ => 0.,
    }
}

fn vector(world: &World, edict: u16, field: &str) -> Vec3 {
    match parity::edict_field(world, edict, field) {
        Ok(QcValue::Vector(v)) => v,
        _ => Vec3::ZERO,
    }
}

impl Player {
    /// The player in client slot `slot`, if somebody is in it.
    pub fn in_slot(world: &World, slot: u16) -> Option<Player> {
        let edict = slot + 1;
        // The places of those who aren't there are kept free, as entities without a class.
        match parity::edict_field(world, edict, "classname") {
            Ok(QcValue::String(class)) if class.as_bytes() == Some(b"player".as_slice()) => {}
            _ => return None,
        }
        let origin = vector(world, edict, "origin");
        Some(Player {
            origin,
            health: number(world, edict, "health"),
            armor: number(world, edict, "armorvalue"),
            items: number(world, edict, "items") as u32,
            frags: number(world, edict, "frags"),
            eyes: origin + vector(world, edict, "view_ofs"),
            weapon: number(world, edict, "weapon") as u32,
            ammo: ["ammo_shells", "ammo_nails", "ammo_rockets", "ammo_cells"]
                .map(|field| number(world, edict, field)),
        })
    }

    pub fn alive(&self) -> bool {
        self.health > 0.
    }
}

/// Something that can be picked up.
struct Thing {
    edict: u16,
    class: String,
    middle: Vec3,
    there: bool,
}

fn things(world: &mut World) -> Vec<Thing> {
    let edicts = ServerCtx::new(world).edicts().iter().map(|(edict, _)| edict).collect::<Vec<_>>();
    let of = |edict| {
        let Ok(QcValue::String(class)) = parity::edict_field(world, edict, "classname") else {
            return None;
        };
        let class = class.to_string_lossy()?.into_owned();
        let kind = ["item_", "weapon_", "info_player_deathmatch"];
        kind.iter().any(|k| class.starts_with(k)).then(|| {
            let (min, max) = (vector(world, edict, "absmin"), vector(world, edict, "absmax"));
            let middle = if class.starts_with("info") {
                vector(world, edict, "origin")
            } else {
                (min + max) / 2.
            };
            // What was taken is there again later, and not solid (`SOLID_TRIGGER`) until then.
            Thing { edict, class, middle, there: number(world, edict, "solid") == 1. }
        })
    };
    edicts.into_iter().filter_map(of).collect()
}

fn yaw(from: Vec3, to: Vec3) -> f32 {
    (to.y - from.y).atan2(to.x - from.x).to_degrees()
}

/// The smallest turn from one direction to another.
fn turn(from: f32, to: f32) -> f32 {
    (to - from + 180.).rem_euclid(360.) - 180.
}

/// Small and always the same for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    fn bell(&mut self, width: f32) -> f32 {
        let (r, a) = (self.roll().max(1e-6), self.roll());
        width * (-2. * r.ln()).sqrt() * (a * std::f32::consts::TAU).cos()
    }

    /// Whether something happens now that happens `often` times a second.
    fn now(&mut self, often: f32, dt: f32) -> bool {
        self.roll() < often * dt
    }
}

/// What a player can be after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Fight whoever is in sight, or go where somebody was seen last.
    Fight,
    /// Get away from them, out of sight.
    Away,
    /// Fetch the nearest one that helps.
    Fetch(Kind),
    /// Look for somebody.
    Look,
}

/// Kinds of things that can be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Health,
    Armor,
    Weapon,
    Ammo,
}

pub const KINDS: [Kind; 4] = [Kind::Health, Kind::Armor, Kind::Weapon, Kind::Ammo];

impl Want {
    /// The numbers by which others name them. Any other lets the player decide.
    pub fn from_number(number: u64) -> Option<Want> {
        Some(match number {
            1 => Want::Fight,
            2 => Want::Away,
            3..=6 => Want::Fetch(KINDS[number as usize - 3]),
            7 => Want::Look,
            _ => return None,
        })
    }
}

impl Kind {
    fn of(class: &str) -> Option<Kind> {
        Some(match class {
            "item_health" => Kind::Health,
            "item_armor1" | "item_armor2" | "item_armorInv" => Kind::Armor,
            "item_shells" | "item_spikes" | "item_rockets" | "item_cells" => Kind::Ammo,
            _ if class.starts_with("weapon_") => Kind::Weapon,
            _ => return None,
        })
    }
}

/// A place, and which way somebody looks there: up or down and around, in degrees.
pub type Pose = (Vec3, f32, f32);

/// What it knows that matters for what to do next.
#[derive(Debug, Clone, Copy)]
pub struct Situation {
    /// Where it is, and which way it looks: up or down and around, in degrees.
    pub at: Pose,
    /// The same of the one in sight.
    pub foe: Option<Pose>,
    /// How far away the one in sight is.
    pub sees: Option<f32>,
    /// For how long the one seen last has been out of sight, in seconds.
    pub lost: Option<f32>,
    /// How good its best weapon is that has something to shoot, from 0 to 5.
    pub armed: f32,
    /// How long it takes to fetch the nearest of each of [`KINDS`] that helps, in seconds, and
    /// where it is.
    pub ways: [Option<(f32, Vec3)>; 4],
}

/// For how long a decision counts if no other comes, in seconds.
const DECIDED: f32 = 3.;

pub struct Bot {
    slot: u16,
    /// What somebody else decided, and when.
    want: Option<(Want, f32)>,
    /// What the path is for.
    path_for: Option<Want>,
    /// Where somebody was seen last, and when. Unlike `last` it isn't used up.
    known: Option<(Vec3, f32)>,
    /// The one in sight.
    facing: Option<Pose>,
    way: Way,
    things: Vec<Thing>,
    looked: f32,
    yaw: f32,
    pitch: f32,
    /// How long somebody has been in sight, in seconds.
    seen: f32,
    /// Where somebody was seen last, and when.
    last: Option<(Vec3, f32)>,
    path: Vec<Vec3>,
    stuck: f32,
    /// Things it could not get to, and until when it leaves them.
    avoid: BTreeMap<u16, f32>,
    heading_for: Option<u16>,
    off: (f32, f32),
    side: f32,
    dice: Dice,
    /// How its weapons shoot.
    pub shots: Shots,
    /// When it shot last.
    shot: f32,
    /// What weapon it holds, and since when.
    holds: (u32, f32),
    /// How the others were at the last tick.
    others: Vec<(u16, f32)>,
    /// Where the one in sight was in the last moments, and when.
    trail: VecDeque<(f32, Vec3)>,
}

impl Bot {
    /// Looks around in the level that is running.
    pub fn new(world: &mut World, slot: u16, seed: u64) -> Option<Bot> {
        let things = things(world);
        let ctx = ServerCtx::new(world);
        let player = ctx.edicts().get(slot + 1)?;
        let mut way = Way::default();
        for thing in &things {
            let lift = if thing.class.starts_with("info") { 1. } else { 8. };
            if thing.class.starts_with("info") || thing.class.starts_with("weapon_") {
                way.grow(&ctx, player, thing.middle + Vec3::Z * lift);
            }
        }
        Some(Bot {
            slot,
            want: None,
            path_for: None,
            known: None,
            facing: None,
            way,
            things,
            looked: 0.,
            yaw: 0.,
            pitch: 0.,
            seen: 0.,
            last: None,
            path: Vec::new(),
            stuck: 0.,
            avoid: BTreeMap::new(),
            heading_for: None,
            off: (0., 0.),
            side: 1.,
            dice: Dice(seed | 1),
            shots: Shots::default(),
            shot: f32::NEG_INFINITY,
            holds: (0, 0.),
            others: Vec::new(),
            trail: VecDeque::new(),
        })
    }

    /// How many spots of the level it knows.
    pub fn knows(&self) -> usize {
        self.way.at.len()
    }

    /// Turns as fast as it can, and returns whether it looks there.
    fn turn_to(&mut self, yaw: f32, pitch: f32, dt: f32) -> bool {
        let off = turn(self.yaw, yaw);
        self.yaw += off.clamp(-TURN * dt, TURN * dt);
        self.pitch += (pitch - self.pitch).clamp(-TURN * dt, TURN * dt);
        off.abs() < 8.
    }

    fn cmd(
        &self,
        dt: f32,
        fwd: f32,
        side: f32,
        attack: bool,
        jump: bool,
        impulse: u32,
    ) -> ClientCmd {
        let mut button_flags = ButtonFlags::empty();
        button_flags.set(ButtonFlags::ATTACK, attack);
        button_flags.set(ButtonFlags::JUMP, jump);
        ClientCmd::Move {
            delta_time: std::time::Duration::from_secs_f32(dt),
            angles: QAngles { pitch_deg: self.pitch, yaw_deg: self.yaw, roll_deg: 0. },
            fwd_move: fwd as i32,
            side_move: side as i32,
            up_move: 0,
            button_flags,
            impulse,
        }
    }

    /// How much this helps it now.
    fn gain(&self, me: &Player, class: &str) -> f32 {
        let best = WEAPONS.iter().filter(|w| me.items & w.1 != 0).map(|w| w.2).fold(1., f32::max);
        let worn = ARMORS.iter().find(|a| me.items & a.0 != 0).map_or(0., |a| a.1);
        // Armor that is no better than what is left of its own can't be picked up.
        let armor = |points: f32| PER_HEALTH * (points - me.armor * worn).max(0.);
        let ammo =
            |kind: usize, more: f32| PER_AMMO * (MOST_AMMO[kind] - me.ammo[kind]).clamp(0., more);
        match class {
            "item_health" => PER_HEALTH * (100. - me.health).clamp(0., 25.),
            // Their points times the share of the damage that they take.
            "item_armor1" => armor(30.),
            "item_armor2" => armor(90.),
            "item_armorInv" => armor(160.),
            "item_shells" => ammo(0, 20.),
            "item_spikes" => ammo(1, 25.),
            "item_rockets" => ammo(2, 5.),
            "item_cells" => ammo(3, 6.),
            _ => WEAPONS.iter().find(|w| w.0 == class).map_or(0., |(_, bit, rank)| {
                let new = if me.items & bit == 0 { PER_AMMO * 25. } else { 0. };
                PER_RANK * (rank - best).max(0.) + new
            }),
        }
    }

    /// Lets it be after this from now on. Without one it decides by itself.
    pub fn decide(&mut self, want: Option<Want>, now: f32) {
        self.want = want.map(|want| (want, now));
    }

    /// The nearest of the things of this kind that help: how far it is, its spot and edict.
    fn nearest(
        &self,
        me: &Player,
        now: f32,
        at: Key,
        cost: &BTreeMap<Key, f32>,
        kind: Kind,
    ) -> Option<(f32, Key, u16)> {
        self.things
            .iter()
            .filter(|t| t.there && Kind::of(&t.class) == Some(kind))
            .filter(|t| self.avoid.get(&t.edict).is_none_or(|until| *until < now))
            .filter(|t| self.gain(me, &t.class) > 0.)
            .filter_map(|t| {
                let spot = self.way.near(t.middle, 60.).filter(|spot| *spot != at)?;
                Some((*cost.get(&spot)?, spot, t.edict))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// How things are for it, if it is alive.
    pub fn situation(&self, world: &World, now: f32) -> Option<Situation> {
        let me = Player::in_slot(world, self.slot).filter(Player::alive)?;
        let known = self.known.filter(|(_, when)| now >= *when);
        let far = known.map(|(p, _)| p.distance(me.origin));
        let (_, bit) = Self::choose(&me, 300.);
        let ways = match self.way.near(me.origin, 900.) {
            Some(at) => {
                let (cost, _) = self.way.all(at, 3000.);
                KINDS.map(|kind| {
                    let (far, spot, _) = self.nearest(&me, now, at, &cost, kind)?;
                    Some((far / RUN, self.way.at[&spot]))
                })
            }
            None => [None; 4],
        };
        Some(Situation {
            at: (me.origin, self.pitch, self.yaw),
            foe: self.facing.filter(|_| self.seen > NOTICE),
            sees: far.filter(|_| self.seen > NOTICE),
            lost: known.filter(|_| self.seen == 0.).map(|(_, when)| now - when),
            armed: WEAPONS.iter().find(|w| w.1 == bit).map_or((bit == 1) as u8 as f32, |w| w.2),
            ways,
        })
    }

    /// The weapon to use at this distance, as its impulse and item bit.
    fn choose(me: &Player, far: f32) -> (u32, u32) {
        let [shells, nails, rockets, cells] = me.ammo;
        [
            (32, 7, rockets >= 1. && far > 160.),
            (64, 8, cells >= 1. && far < 600.),
            (8, 5, nails >= 4.),
            (2, 3, shells >= 2.),
            (16, 6, rockets >= 1. && far > 160.),
            (4, 4, nails >= 2.),
            (1, 2, shells >= 1.),
        ]
        .into_iter()
        .find(|&(bit, _, ok)| me.items & bit != 0 && ok)
        .map_or((1, 4096), |(bit, impulse, _)| (impulse, bit))
    }

    /// Looks through the eyes of whoever is in its slot without playing, so that
    /// [`Bot::situation`] tells how things are for them.
    pub fn watch(&mut self, world: &mut World, slots: u16, now: f32, dt: f32) {
        if let Some(angles) = parity::edict_angles(world, self.slot + 1) {
            // A body leans a third as much as it looks up or down.
            (self.pitch, self.yaw) = (-3. * angles.x, angles.y);
        }
        match Player::in_slot(world, self.slot).filter(Player::alive) {
            Some(me) => {
                self.look(world, slots, &me, now, dt);
            }
            None => (self.seen, self.known) = (0., None),
        }
    }

    /// What it does for the next `dt` seconds.
    pub fn think(&mut self, world: &mut World, slots: u16, now: f32, dt: f32) -> Option<ClientCmd> {
        let me = Player::in_slot(world, self.slot)?;
        if !me.alive() {
            self.path.clear();
            self.seen = 0.;
            self.known = None;
            return Some(self.cmd(dt, 0., 0., false, (now * 4.) as i32 % 2 == 0, 0));
        }
        let foe = self.look(world, slots, &me, now, dt);
        self.watch_shots(world, slots, &me, now);
        Some(self.act(&ServerCtx::new(world), &me, foe.as_ref(), now, dt))
    }

    /// Learns from its own shots in the air.
    fn watch_shots(&mut self, world: &mut World, slots: u16, me: &Player, now: f32) {
        let others = (0..slots).filter(|slot| *slot != self.slot);
        let others = others.filter_map(|slot| Some((slot, Player::in_slot(world, slot)?)));
        let others = others.collect::<Vec<_>>();
        let was = std::mem::take(&mut self.others);
        self.others = others.iter().map(|(slot, p)| (*slot, p.health + p.armor)).collect();
        if self.holds.0 != me.weapon || now < self.holds.1 {
            self.holds = (me.weapon, now);
        }
        if !(0. ..WATCHES).contains(&(now - self.shot)) {
            return;
        }
        let around = others.iter().filter_map(|(slot, p)| {
            let (_, had) = was.iter().find(|(s, had)| s == slot && *had > 0.)?;
            Some((p.origin, *had > p.health + p.armor))
        });
        let around = around.collect::<Vec<_>>();
        let ctx = ServerCtx::new(world);
        let Some(mine) = ctx.edicts().get(self.slot + 1) else { return };
        let edicts = ctx.edicts().iter().map(|(edict, _)| edict).filter(|edict| *edict > slots);
        let edicts = edicts.collect::<Vec<_>>();
        let air = edicts.into_iter().filter(|edict| {
            SHOT.contains(&number(world, *edict, "movetype"))
                && matches!(parity::edict_field(world, *edict, "owner"), Ok(QcValue::Entity(e)) if e == mine)
        });
        let air = air.map(|edict| (edict, vector(world, edict, "origin"))).collect::<Vec<_>>();
        let weapon = (now - self.holds.1 >= HOLDS).then_some(me.weapon);
        let look = (weapon, self.yaw, self.pitch);
        if let Some(weapon) = self.shots.watch(now, look, &air, &around) {
            println!("learned how weapon {weapon} shoots: {:?}", self.shots.of(weapon));
        }
    }

    /// Whoever it notices.
    fn look(
        &mut self,
        world: &mut World,
        slots: u16,
        me: &Player,
        now: f32,
        dt: f32,
    ) -> Option<Player> {
        if now - self.looked > 0.25 || now < self.looked {
            (self.things, self.looked) = (things(world), now);
        }

        // Whoever is nearest of those in the open, and before its eyes unless it is fighting.
        let others = (0..slots).filter(|slot| *slot != self.slot);
        let others = others.filter_map(|slot| Some((slot, Player::in_slot(world, slot)?)));
        let others = others.collect::<Vec<_>>();
        let ctx = ServerCtx::new(world);
        let foe = others
            .iter()
            .filter(|(_, foe)| foe.alive())
            .filter(|(_, foe)| {
                let ahead = turn(self.yaw, yaw(me.eyes, foe.origin)).abs() < SIGHT;
                (ahead || self.seen > NOTICE) && trace(&ctx, me.eyes, foe.eyes, true).ratio >= 1.
            })
            .min_by(|(_, a), (_, b)| {
                a.origin.distance(me.origin).total_cmp(&b.origin.distance(me.origin))
            })
            .copied();
        self.facing = foe.map(|(slot, foe)| {
            let angles = parity::edict_angles(ctx.world, slot + 1).unwrap_or_default();
            (foe.origin, -3. * angles.x, angles.y)
        });
        let foe = foe.map(|(_, foe)| foe);
        self.trail.retain(|(when, _)| (0. ..=PACE).contains(&(now - when)));
        match foe {
            Some(foe) => {
                // Nobody runs that far in a tick; it is somebody else, or a teleporter.
                if self.trail.back().is_some_and(|(_, p)| p.distance(foe.origin) > 60.) {
                    self.trail.clear();
                }
                self.trail.push_back((now, foe.origin));
                self.seen += dt;
                self.last = Some((foe.origin, now));
                self.known = self.last;
            }
            None => {
                self.seen = 0.;
                self.trail.clear();
            }
        }
        foe.filter(|_| self.seen > NOTICE)
    }

    fn act(
        &mut self,
        ctx: &ServerCtx,
        me: &Player,
        foe: Option<&Player>,
        now: f32,
        dt: f32,
    ) -> ClientCmd {
        let want = self.want.filter(|(_, when)| (0. ..DECIDED).contains(&(now - when)));
        let Some((want, _)) = want else {
            if let Some(foe) = foe {
                return self.fight(ctx, me, foe, now, dt);
            }
            if self.path.is_empty() && self.seen == 0. {
                self.plan(me, now);
            }
            return self.walk(me, now, dt);
        };

        if let Some(foe) = foe
            && matches!(want, Want::Fight | Want::Look)
        {
            return self.fight(ctx, me, foe, now, dt);
        }
        if self.path.is_empty() || self.path_for != Some(want) {
            self.plan_for(me, ctx, now, want);
        }
        // It shoots while it goes, if somebody is before it.
        let Some(foe) = foe else { return self.walk(me, now, dt) };
        let (attack, impulse, _) = self.aim(ctx, me, foe, now, dt);
        let (fwd, side, jump) = self.steps(me, now, dt);
        self.cmd(dt, fwd, side, attack, jump, impulse)
    }

    /// Aims, and returns whether to shoot, the weapon to change to and how to move for it.
    fn aim(
        &mut self,
        ctx: &ServerCtx,
        me: &Player,
        foe: &Player,
        now: f32,
        dt: f32,
    ) -> (bool, u32, f32) {
        if self.dice.now(3., dt) {
            self.off = (self.dice.bell(MISS), self.dice.bell(MISS / 2.));
        }
        let far = me.eyes.distance(foe.origin);
        let (impulse, bit) = Self::choose(me, far);
        let ready = me.weapon == bit;
        // How they go on, but not through a wall.
        let pace = match (self.trail.front(), self.trail.back()) {
            (Some((from, a)), Some((to, b))) if to - from >= PACE_FROM => (*b - *a) / (to - from),
            _ => Vec3::ZERO,
        };
        let blast = self.shots.of(bit).is_some_and(|shot| shot.reach > BLAST);
        let high = if blast && me.origin.z > foe.origin.z - 8. { HULL.0.z } else { 6. };
        let there = |t: f32| {
            let to = foe.origin + pace.with_z(0.) * t;
            trace(ctx, foe.origin, to, false).end + Vec3::Z * high
        };
        let (pitch, yaw, _) = self.shots.aim(bit, me.eyes, there);
        let on = self.turn_to(yaw + self.off.0, pitch + self.off.1, dt);
        if on && ready {
            self.shot = now;
        }
        let fwd = if far > 400. || bit == 4096 { RUN } else { 0. };
        (on && ready, if ready { 0 } else { impulse }, fwd)
    }

    fn fight(
        &mut self,
        ctx: &ServerCtx,
        me: &Player,
        foe: &Player,
        now: f32,
        dt: f32,
    ) -> ClientCmd {
        if self.dice.now(0.8, dt) {
            self.side = -self.side;
        }
        let (attack, impulse, fwd) = self.aim(ctx, me, foe, now, dt);
        self.path.clear();
        self.cmd(dt, fwd, RUN * self.side, attack, false, impulse)
    }

    /// The way to what somebody else decided. If there is none it goes anywhere.
    fn plan_for(&mut self, me: &Player, ctx: &ServerCtx, now: f32, want: Want) {
        self.stuck = 0.;
        self.heading_for = None;
        self.path.clear();
        self.path_for = Some(want);
        let Some(at) = self.way.near(me.origin, 900.) else { return };
        let (cost, from) = self.way.all(at, 3000.);
        let goal = match want {
            Want::Fetch(kind) => self.nearest(me, now, at, &cost, kind).map(|(_, spot, edict)| {
                self.heading_for = Some(edict);
                spot
            }),
            Want::Fight => self
                .known
                .and_then(|(p, _)| self.way.near(p, 90.))
                .filter(|spot| *spot != at && cost.contains_key(spot)),
            Want::Away => self.known.and_then(|(from, _)| {
                let near = cost.iter().filter(|(_, far)| (150. ..1500.).contains(*far));
                let near = near.map(|(spot, _)| *spot).collect::<Vec<_>>();
                let some = (0..40).filter_map(|_| {
                    near.get((self.dice.roll() * near.len() as f32) as usize).copied()
                });
                let worth = |spot: &Key| {
                    let p = self.way.at[spot];
                    let hidden = trace(ctx, from, p + Vec3::Z * 22., true).ratio < 1.;
                    p.distance(from) + if hidden { 600. } else { 0. } - cost[spot] * 0.3
                };
                some.collect::<Vec<_>>().into_iter().max_by(|a, b| worth(a).total_cmp(&worth(b)))
            }),
            Want::Look => None,
        };
        let goal = goal.unwrap_or_else(|| {
            let any = cost.keys().copied().collect::<Vec<_>>();
            any.get((self.dice.roll() * any.len() as f32) as usize).copied().unwrap_or(at)
        });
        self.path = self.way.back(&from, goal);
    }

    /// Decides where to go: to what helps most for the time it takes, else to where somebody was
    /// seen last, else anywhere.
    fn plan(&mut self, me: &Player, now: f32) {
        self.stuck = 0.;
        self.heading_for = None;
        let Some(at) = self.way.near(me.origin, 900.) else { return };
        let (cost, from) = self.way.all(at, 3000.);
        let best = self
            .things
            .iter()
            .filter(|t| t.there && self.avoid.get(&t.edict).is_none_or(|until| *until < now))
            .filter_map(|t| {
                let spot = self.way.near(t.middle, 60.).filter(|spot| *spot != at)?;
                Some((self.gain(me, &t.class) / (cost.get(&spot)? / RUN + 1.), spot, t.edict))
            })
            .filter(|(worth, ..)| *worth > 0.)
            .max_by(|a, b| a.0.total_cmp(&b.0));
        let seen = self.last.take().filter(|(_, when)| now - when < 6.);
        let seen = seen.and_then(|(p, _)| self.way.near(p, 90.)).filter(|k| cost.contains_key(k));
        let goal = match (best, seen) {
            // Unhurt it goes after somebody it has just seen.
            (_, Some(spot)) if me.health >= 60. && spot != at => spot,
            (Some((_, spot, edict)), _) => {
                self.heading_for = Some(edict);
                spot
            }
            _ => {
                let any = cost.keys().copied().collect::<BTreeSet<_>>();
                let pick = (self.dice.roll() * any.len() as f32) as usize;
                any.into_iter().nth(pick).unwrap_or(at)
            }
        };
        self.path = self.way.back(&from, goal);
    }

    fn walk(&mut self, me: &Player, now: f32, dt: f32) -> ClientCmd {
        self.arrive(me);
        if !self.path.is_empty() {
            let ahead = self.path[self.path.len().min(4) - 1];
            self.turn_to(yaw(me.origin, ahead), 0., dt);
        }
        let (fwd, side, jump) = self.steps(me, now, dt);
        self.cmd(dt, fwd, side, false, jump, 0)
    }

    /// Leaves out the spots of the path that it has reached.
    fn arrive(&mut self, me: &Player) {
        while let Some(to) = self.path.first()
            && (to.truncate().distance(me.origin.truncate()) < CELL)
            && (to.z - me.origin.z).abs() < 60.
        {
            self.path.remove(0);
            self.stuck = 0.;
        }
    }

    /// How to move along the path, wherever it looks: forward, to the side and whether to jump.
    fn steps(&mut self, me: &Player, now: f32, dt: f32) -> (f32, f32, bool) {
        self.arrive(me);
        self.stuck += dt;
        if self.stuck > 2.5 {
            if let Some(edict) = self.heading_for.take() {
                self.avoid.insert(edict, now + 15.);
            }
            self.path.clear();
            self.stuck = 0.;
        }
        let Some(&to) = self.path.first() else { return (0., 0., false) };
        let off = (yaw(me.origin, to) - self.yaw).to_radians();
        let up = to.z - me.origin.z > STEP && to.truncate().distance(me.origin.truncate()) < 70.;
        // Once a second, if it doesn't get on.
        let jump = up || self.stuck > 1. && self.stuck % 1. < dt;
        (RUN * off.cos(), -RUN * off.sin(), jump)
    }
}
