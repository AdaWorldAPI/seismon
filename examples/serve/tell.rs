//! Tells whoever listens how the players are doing: a line of JSON for every state.
//!
//! ```text
//! {"time":12.5,"players":[{"health":100,"armorvalue":0,"items":4097,"frags":0},…]}
//! ```
//!
//! The computer player is the first. Twice a second the line also has what matters for what it does
//! next: how far away the one in sight is, for how long the one seen last is out of sight, how good
//! its weapon is, and how many seconds health, armor, a weapon and ammo are away. `null` is what
//! there isn't:
//!
//! ```text
//! "first":{"sees":310.5,"lost":null,"armed":3,"ways":[2.1,null,4.0,1.2],
//!          "at":[x,y,z,pitch,yaw],"foe":[x,y,z,pitch,yaw],"where":[[x,y,z],null,[x,y,z],[x,y,z]]}
//! ```
//!
//! `"at"` is where it is and which way it looks, `"foe"` the same of the one in sight, and
//! `"where"` the places of the four.
//!
//! `"second"` says the same for the next player, if there is one.
//!
//! Whoever listens can decide what it does until the next such line, with a line of their own:
//! `{"want":1}` to fight, `2` to get away, `3` to `6` to fetch one of these four, `7` to look for
//! somebody, and `0` to leave it to the player.
//!
//! The same line has what the computer player learned of its weapons, by their item bits:
//!
//! ```text
//! "shots":{"32":{"ahead":1000.0,"up":0.0,"falls":0.0,"reach":150.0,"seen":12}}
//! ```
//!
//! Whoever listens can keep that, and send it back another time in a line like
//! `{"shots":{"32":{…}}}`. See [`Shot`] for what it means.

use std::{
    fmt::Write as _,
    io::{self, ErrorKind, Read as _, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    time::{Duration, Instant},
};

use bevy::prelude::*;

use crate::{
    bot::{Player, Pose, Situation},
    shots::{Shot, Shots},
};

/// More than this many can't listen at once.
const MOST: usize = 8;

/// The longest line that somebody who listens may send.
const LONGEST: usize = 2048;

struct Listener {
    stream: TcpStream,
    /// What of a line has come so far.
    said: Vec<u8>,
}

impl Listener {
    /// The last number that was decided on, and in `shots` what they know of weapons. An error if
    /// they are gone or say something else.
    fn want(&mut self, shots: &mut Shots) -> io::Result<Option<u64>> {
        let mut bytes = [0; LONGEST];
        match self.stream.read(&mut bytes) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => self.said.extend(&bytes[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        }
        let mut want = None;
        while let Some(end) = self.said.iter().position(|b| *b == b'\n') {
            let line = self.said.drain(..=end).collect::<Vec<_>>();
            let line = serde_json::from_slice::<serde_json::Value>(&line)?;
            let (decided, theirs) = (line["want"].as_u64(), line["shots"].as_object());
            if decided.is_none() && theirs.is_none() {
                return Err(ErrorKind::InvalidData.into());
            }
            want = decided.or(want);
            for (weapon, shot) in theirs.into_iter().flatten() {
                let weapon = weapon.parse().map_err(|_| ErrorKind::InvalidData)?;
                let of = |name: &str| shot[name].as_f64().map(|v| v as f32);
                let known =
                    (of("ahead"), of("up"), of("falls"), of("reach"), shot["seen"].as_u64());
                let (Some(ahead), Some(up), Some(falls), Some(reach), Some(seen)) = known else {
                    return Err(ErrorKind::InvalidData.into());
                };
                let seen = seen.try_into().unwrap_or(u32::MAX);
                shots.hear(weapon, Shot { ahead, up, falls, reach, seen });
            }
        }
        if self.said.len() > LONGEST { Err(ErrorKind::InvalidData.into()) } else { Ok(want) }
    }
}

pub struct Teller {
    door: TcpListener,
    listening: Vec<Listener>,
}

impl Teller {
    pub fn open(address: &str) -> io::Result<Self> {
        let door = TcpListener::bind(address)?;
        door.set_nonblocking(true)?;
        Ok(Self { door, listening: Vec::new() })
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.door.local_addr()
    }

    /// Lets in whoever wants to listen.
    pub fn let_in(&mut self) {
        while let Ok((stream, _)) = self.door.accept() {
            if self.listening.len() < MOST && stream.set_nonblocking(true).is_ok() {
                let _ = stream.set_nodelay(true);
                self.listening.push(Listener { stream, said: Vec::new() });
            }
        }
    }

    /// Tells the state of everybody in the first `slots` slots. Whoever doesn't keep up is
    /// dropped, so that the game never waits.
    pub fn tell(
        &mut self,
        world: &World,
        slots: u16,
        time: Duration,
        situations: [Option<Situation>; 2],
        shots: &Shots,
    ) {
        self.let_in();
        if self.listening.is_empty() {
            return;
        }
        let players = (0..slots).filter_map(|slot| Player::in_slot(world, slot));
        let line = line(time.as_secs_f32(), players, situations, shots);
        self.listening.retain_mut(|to| to.stream.write_all(line.as_bytes()).is_ok());
    }

    /// What somebody who listens decided since the last time, waiting up to `patience` for it. What
    /// they know of weapons goes to `shots`.
    pub fn want(&mut self, patience: Duration, shots: &mut Shots) -> Option<u64> {
        let start = Instant::now();
        loop {
            let mut want = None;
            self.listening.retain_mut(|from| match from.want(shots) {
                Ok(said) => {
                    want = said.or(want);
                    true
                }
                Err(_) => false,
            });
            if want.is_some() || self.listening.is_empty() || start.elapsed() >= patience {
                return want;
            }
            std::thread::yield_now();
        }
    }

    /// Whether anybody listens.
    pub fn is_heard(&self) -> bool {
        !self.listening.is_empty()
    }
}

fn line(
    time: f32,
    players: impl Iterator<Item = Player>,
    of: [Option<Situation>; 2],
    shots: &Shots,
) -> String {
    let or_null = |v: Option<f32>| v.map_or("null".into(), |v| format!("{v:.2}"));
    let mut line = format!("{{\"time\":{time},\"players\":[");
    for (n, p) in players.enumerate() {
        let comma = if n == 0 { "" } else { "," };
        let _ = write!(
            line,
            "{comma}{{\"health\":{},\"armorvalue\":{},\"items\":{},\"frags\":{}}}",
            p.health, p.armor, p.items, p.frags
        );
    }
    line.push(']');
    if of.iter().any(Option::is_some) {
        let all = shots.all().map(|(weapon, Shot { ahead, up, falls, reach, seen })| {
            let flies = format!("\"ahead\":{ahead},\"up\":{up},\"falls\":{falls}");
            format!("\"{weapon}\":{{{flies},\"reach\":{reach},\"seen\":{seen}}}")
        });
        let _ = write!(line, ",\"shots\":{{{}}}", all.collect::<Vec<_>>().join(","));
    }
    for (whose, situation) in ["first", "second"].into_iter().zip(of) {
        let Some(Situation { at, foe, sees, lost, armed, ways }) = situation else { continue };
        let place = |p: Vec3| format!("{:.0},{:.0},{:.0}", p.x, p.y, p.z);
        let pose = |(p, pitch, yaw): Pose| format!("[{},{pitch:.0},{yaw:.0}]", place(p));
        let (at, foe) = (pose(at), foe.map_or("null".into(), pose));
        let spots = ways.map(|w| w.map_or("null".into(), |(_, p)| format!("[{}]", place(p))));
        let spots = spots.join(",");
        let [sees, lost] = [sees, lost].map(or_null);
        let ways = ways.map(|w| or_null(w.map(|w| w.0))).join(",");
        let _ = write!(
            line,
            ",\"{whose}\":{{\"sees\":{sees},\"lost\":{lost},\"armed\":{armed},\"ways\":[{ways}],\"at\":{at},\"foe\":{foe},\"where\":[{spots}]}}"
        );
    }
    line.push_str("}\n");
    line
}
