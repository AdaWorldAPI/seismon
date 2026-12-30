//! Tells whoever listens how the players are doing: a line of JSON for every state.

use std::{
    fmt::Write as _,
    io::{self, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    time::Duration,
};

use bevy::prelude::*;

use crate::bot::Player;

/// More than this many can't listen at once.
const MOST: usize = 8;

pub struct Teller {
    door: TcpListener,
    listening: Vec<TcpStream>,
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

    /// Tells the state of everybody in the first `slots` slots. Whoever doesn't keep up is
    /// dropped, so that the game never waits.
    pub fn tell(&mut self, world: &World, slots: u16, time: Duration) {
        while let Ok((stream, _)) = self.door.accept() {
            if self.listening.len() < MOST && stream.set_nonblocking(true).is_ok() {
                self.listening.push(stream);
            }
        }
        if self.listening.is_empty() {
            return;
        }
        let players = (0..slots).filter_map(|slot| Player::in_slot(world, slot));
        let line = line(time.as_secs_f32(), players);
        self.listening.retain_mut(|stream| stream.write_all(line.as_bytes()).is_ok());
    }
}

fn line(time: f32, players: impl Iterator<Item = Player>) -> String {
    let mut line = format!("{{\"time\":{time},\"players\":[");
    for (n, p) in players.enumerate() {
        let comma = if n == 0 { "" } else { "," };
        let _ = write!(
            line,
            "{comma}{{\"health\":{},\"armorvalue\":{},\"items\":{},\"frags\":{}}}",
            p.health, p.armor, p.items, p.frags
        );
    }
    line.push_str("]}\n");
    line
}
