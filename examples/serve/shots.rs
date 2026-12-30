//! How shots fly, learned for each weapon by watching one's own, and where to aim for them to hit.
//!
//! Nothing is known at first, so everything is aimed straight at somebody. What takes no time, as a
//! shotgun, never shows a shot in the air, and stays that way. For the others the first few shots
//! tell how fast they leave, how much they rise on top of that, how much they fall, and how far
//! from where they end they still hurt.

use std::collections::BTreeMap;

use bevy::prelude::*;

/// For so long at most a shot is watched, in seconds. Later it may have bounced.
const WATCH: f32 = 0.3;
/// So many places of a shot are needed to tell how it flies.
const PLACES: usize = 4;
/// It may be so far off a curve, in units. More, and it hit something.
const OFF: f32 = 3.;
/// Falling slower than this isn't falling, in units a second squared.
const FALLS: f32 = 100.;
/// A new shot counts at least one part in so many, so that a change is learned as well.
const COUNTS: f32 = 20.;
/// Whoever is hurt nearer than this to where a shot ends was hit by it, and further away than that
/// wasn't hurt by it, in units.
const HIT: f32 = 40.;
const FAR: f32 = 200.;
/// For so long at most somebody goes on as they do, in seconds.
const GOES_ON: f32 = 1.;

/// The fastest that is believed if somebody else says so.
const BELIEVED: f32 = 10_000.;

/// What is known of a weapon's shots.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Shot {
    /// How fast they leave where one looks, and upwards from there, in units a second.
    pub ahead: f32,
    pub up: f32,
    /// How fast they fall faster, in units a second squared.
    pub falls: f32,
    /// The furthest from where one ended that it still hurt somebody, in units.
    pub reach: f32,
    /// How many were watched.
    pub seen: u32,
}

/// A shot in the air.
#[derive(Debug, Clone)]
struct Flight {
    weapon: u32,
    /// Which way one looked: ahead and up.
    look: (Vec3, Vec3),
    /// Where it was, and when.
    places: Vec<(f32, Vec3)>,
    /// Where it was last.
    last: Vec3,
}

#[derive(Debug, Clone, Default)]
pub struct Shots {
    known: BTreeMap<u32, Shot>,
    flying: BTreeMap<u16, Flight>,
}

/// Which way is ahead and up for somebody who looks there, in degrees.
fn look(yaw: f32, pitch: f32) -> (Vec3, Vec3) {
    let ((sy, cy), (sp, cp)) = (yaw.to_radians().sin_cos(), pitch.to_radians().sin_cos());
    (Vec3::new(cy * cp, sy * cp, -sp), Vec3::new(cy * sp, sy * sp, cp))
}

impl Flight {
    /// How fast it left and how it falls, if that can be told.
    fn curve(&self) -> Option<(Vec3, f32)> {
        if self.places.len() < PLACES {
            return None;
        }
        let (start, from) = self.places[0];
        let n = self.places.len() as f32;
        let points = || self.places.iter().map(|(t, p)| (t - start, *p - from));
        // The best line for the way over the ground, and the best curve for the height.
        let sum = |f: &dyn Fn(f32, Vec3) -> f32| points().map(|(t, p)| f(t, p)).sum::<f32>();
        let (t1, t2) = (sum(&|t, _| t), sum(&|t, _| t * t));
        let (t3, t4) = (sum(&|t, _| t.powi(3)), sum(&|t, _| t.powi(4)));
        let p1 = points().map(|(_, p)| p).sum::<Vec3>();
        let pt = points().map(|(t, p)| p * t).sum::<Vec3>();
        let level = (pt * n - p1 * t1) / (n * t2 - t1 * t1);
        let z2 = sum(&|t, p| p.z * t * t);
        let m = Mat3::from_cols(Vec3::new(n, t1, t2), Vec3::new(t1, t2, t3), Vec3::new(t2, t3, t4));
        let c = m.inverse() * Vec3::new(p1.z, pt.z, z2);
        let left = level.with_z(c.y);
        let begins = ((p1 - level * t1) / n).with_z(c.x);
        let falls = -2. * c.z;
        let at = |t: f32| begins + left * t - Vec3::Z * falls * t * t / 2.;
        let fits = points().all(|(t, p)| p.distance(at(t)) < OFF);
        (fits && left.is_finite() && falls.is_finite()).then_some((left, falls))
    }
}

impl Shots {
    /// What is known of the shots of this weapon.
    pub fn of(&self, weapon: u32) -> Option<&Shot> {
        self.known.get(&weapon)
    }

    /// All that is known, by the item bit of the weapon.
    pub fn all(&self) -> impl Iterator<Item = (u32, &Shot)> {
        self.known.iter().map(|(weapon, shot)| (*weapon, shot))
    }

    /// Takes what somebody else knows of a weapon, if they watched more of its shots. What can't be
    /// is left out.
    pub fn hear(&mut self, weapon: u32, shot: Shot) {
        let sane = [shot.ahead, shot.up, shot.falls].iter().all(|v| v.abs() < BELIEVED)
            && (0. ..=FAR).contains(&shot.reach);
        if sane && shot.seen > self.known.get(&weapon).map_or(0, |known| known.seen) {
            self.known.insert(weapon, shot);
        }
    }

    /// Watches the shots in the air: each by its number, and where it is. `weapon`, `yaw` and
    /// `pitch` are those of who shoots them, and `hurt` is where others are who were just hurt.
    /// Returns the weapon of which something is known for the first time.
    pub fn watch(
        &mut self,
        now: f32,
        (weapon, yaw, pitch): (u32, f32, f32),
        air: &[(u16, Vec3)],
        hurt: &[Vec3],
    ) -> Option<u32> {
        let mut new = None;
        let gone = |id: &u16| !air.iter().any(|(other, _)| other == id);
        let ended =
            self.flying.extract_if(.., |id, _| gone(id)).map(|(_, f)| f).collect::<Vec<_>>();
        // Of several it can't be told which one hurt somebody.
        if let ([flight], [place]) = (&ended[..], hurt)
            && let Some(shot) = self.known.get_mut(&flight.weapon)
            && (HIT..FAR).contains(&place.distance(flight.last))
        {
            shot.reach = shot.reach.max(place.distance(flight.last));
        }
        for flight in &ended {
            new = self.learn(flight).or(new);
        }
        for &(id, place) in air {
            let look = look(yaw, pitch);
            let flight = self.flying.entry(id).or_insert_with(|| Flight {
                weapon,
                look,
                places: Vec::new(),
                last: place,
            });
            flight.last = place;
            let since = flight.places.first().map_or(0., |(start, _)| now - start);
            if (0. ..=WATCH).contains(&since) {
                flight.places.push((now, place));
            } else if !flight.places.is_empty() {
                let flight = flight.clone();
                new = self.learn(&flight).or(new);
                if let Some(flight) = self.flying.get_mut(&id) {
                    // It is known. From now on only its end matters.
                    flight.places = Vec::with_capacity(0);
                    flight.places.push((f32::NEG_INFINITY, place));
                }
            }
        }
        new
    }

    fn learn(&mut self, flight: &Flight) -> Option<u32> {
        let (left, falls) = flight.curve()?;
        let shot = self.known.entry(flight.weapon).or_default();
        shot.seen += 1;
        let part = 1. / (shot.seen as f32).min(COUNTS);
        shot.ahead += part * (left.dot(flight.look.0) - shot.ahead);
        shot.up += part * (left.dot(flight.look.1) - shot.up);
        shot.falls += part * (falls - shot.falls);
        (shot.seen == 1).then_some(flight.weapon)
    }

    /// Where to look to hit somebody with this weapon, up or down and around in degrees, and how
    /// long the shot takes. `there` is where they are in so many seconds.
    pub fn aim(&self, weapon: u32, from: Vec3, there: impl Fn(f32) -> Vec3) -> (f32, f32, f32) {
        let straight = |to: Vec3| {
            let way = to - from;
            let level = way.truncate().length();
            (-way.z.atan2(level).to_degrees(), way.y.atan2(way.x).to_degrees())
        };
        let Some(shot) = self.known.get(&weapon).filter(|s| s.ahead.hypot(s.up) > 1.) else {
            let (pitch, yaw) = straight(there(0.));
            return (pitch, yaw, 0.);
        };
        let fast = shot.ahead.hypot(shot.up);
        let mut aim = (0., 0., 0_f32);
        for _ in 0..8 {
            let to = there(aim.2.min(GOES_ON));
            let (pitch, yaw) = straight(to);
            let (level, high) = ((to - from).truncate().length(), to.z - from.z);
            let rises = if shot.falls > FALLS && level > 1. {
                // The lower one of the two arcs that get there, or as far as it gets.
                let (g, v) = (shot.falls, fast * fast);
                let rest = v * v - g * (g * level * level + 2. * high * v);
                ((v - rest.max(0.).sqrt()) / (g * level)).atan()
            } else {
                -pitch.to_radians()
            };
            let time = if level > 1. { level / (fast * rises.cos()) } else { high.abs() / fast };
            // It leaves higher than where one looks.
            let above = shot.up.atan2(shot.ahead);
            aim = (-(rises - above).to_degrees(), yaw, time);
        }
        aim
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: f32 = 0.025;
    const ROCKET: u32 = 32;
    const GRENADE: u32 = 16;

    /// Where a shot is after so many seconds.
    fn flies((ahead, up, falls): (f32, f32, f32), yaw: f32, pitch: f32, t: f32) -> Vec3 {
        let (a, u) = look(yaw, pitch);
        (a * ahead + u * up) * t - Vec3::Z * falls * t * t / 2.
    }

    /// Watches `shots` shots of a weapon in different directions.
    fn watched(weapon: u32, how: (f32, f32, f32), shots: u16) -> Shots {
        let mut known = Shots::default();
        for n in 0..shots {
            let (yaw, pitch) = (40. * n as f32, 10. - 7. * n as f32);
            for tick in 0..20 {
                let t = tick as f32 * TICK;
                let air = [(100 + n, flies(how, yaw, pitch, t))];
                let new = known.watch(n as f32 * 5. + t, (weapon, yaw, pitch), &air, &[]);
                assert_eq!(new.is_some(), n == 0 && tick == 13, "{n} {tick}");
            }
            known.watch(n as f32 * 5. + 1., (weapon, yaw, pitch), &[], &[]);
        }
        known
    }

    fn close(a: f32, b: f32, by: f32) -> bool {
        (a - b).abs() < by
    }

    #[test]
    fn how_a_weapon_shoots_is_learned_by_watching() {
        for (weapon, how) in [(ROCKET, (1000., 0., 0.)), (GRENADE, (600., 200., 800.))] {
            let known = watched(weapon, how, 3);
            let shot = known.of(weapon).unwrap();
            assert!(close(shot.ahead, how.0, 3.) && close(shot.up, how.1, 3.), "{shot:?}");
            assert!(close(shot.falls, how.2, 20.) && shot.seen == 3, "{shot:?}");
            assert_eq!(known.of(1), None);
        }
    }

    #[test]
    fn a_shot_that_bounced_or_was_too_short_teaches_nothing() {
        let mut known = Shots::default();
        for tick in 0..12 {
            // It comes back from a wall.
            let x = 1000. * TICK * if tick < 6 { tick } else { 12 - tick } as f32;
            known.watch(tick as f32 * TICK, (ROCKET, 0., 0.), &[(100, Vec3::X * x)], &[]);
        }
        known.watch(1., (ROCKET, 0., 0.), &[(101, Vec3::X)], &[]);
        known.watch(2., (ROCKET, 0., 0.), &[], &[]);
        assert_eq!(known.of(ROCKET), None);
    }

    #[test]
    fn what_somebody_else_knows_better_is_taken() {
        let shot = |ahead, seen| Shot { ahead, seen, ..default() };
        let mut known = watched(ROCKET, (1000., 0., 0.), 2);
        for (heard, ahead) in [(shot(900., 2), 1000.), (shot(900., 3), 900.)] {
            known.hear(ROCKET, heard);
            assert!(close(known.of(ROCKET).unwrap().ahead, ahead, 1.));
        }
        for bad in [shot(f32::NAN, 9), shot(1e6, 9), Shot { reach: -1., ..shot(1., 9) }] {
            known.hear(ROCKET, bad);
            known.hear(GRENADE, bad);
        }
        let all = known.all().map(|(weapon, shot)| (weapon, shot.seen)).collect::<Vec<_>>();
        assert_eq!(all, [(ROCKET, 3)]);
    }

    #[test]
    fn unknown_weapons_are_aimed_straight() {
        let (pitch, yaw, time) = Shots::default().aim(1, Vec3::ZERO, |_| Vec3::new(0., 100., 100.));
        assert!(close(pitch, -45., 0.01) && close(yaw, 90., 0.01) && time == 0.);
    }

    /// Somebody runs past, above or below, and the shot meets them.
    #[test]
    fn known_ones_meet_whoever_goes_on_as_they_do() {
        for (weapon, how) in [(ROCKET, (1000., 0., 0.)), (GRENADE, (600., 200., 800.))] {
            let known = watched(weapon, how, 3);
            for far in [150., 300., 500.] {
                for high in [-80., 0., 40.] {
                    for side in [-320., 0., 320.] {
                        let there = |t: f32| Vec3::new(far, side * t, high);
                        let (pitch, yaw, time) = known.aim(weapon, Vec3::ZERO, there);
                        if weapon == GRENADE && time > GOES_ON {
                            continue;
                        }
                        let miss = flies(how, yaw, pitch, time).distance(there(time));
                        assert!(miss < 6., "{weapon} {far} {high} {side}: {miss} after {time}");
                    }
                }
            }
        }
    }

    #[test]
    fn how_far_it_hurts_is_learned_where_it_ends() {
        let mut known = watched(ROCKET, (1000., 0., 0.), 1);
        let air = |x: f32| [(7, Vec3::X * x)];
        for (off, reach) in [(90., 90.), (60., 90.), (20., 90.), (500., 90.), (110., 110.)] {
            known.watch(50., (ROCKET, 0., 0.), &air(300.), &[]);
            known.watch(50.1, (ROCKET, 0., 0.), &[], &[Vec3::new(300., off, 0.)]);
            assert!(close(known.of(ROCKET).unwrap().reach, reach, 0.1), "{off}");
        }
        // Two ended at once, so it could have been either.
        known.watch(60., (ROCKET, 0., 0.), &[(7, Vec3::ZERO), (8, Vec3::X * 300.)], &[]);
        known.watch(60.1, (ROCKET, 0., 0.), &[], &[Vec3::Y * 190.]);
        assert!(close(known.of(ROCKET).unwrap().reach, 110., 0.1));
    }
}
