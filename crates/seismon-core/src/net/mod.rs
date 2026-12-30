//! Networking. The protocol-independent messages live in [`seismon_net`], and the NetQuake-family
//! wire protocols in [`seismon_net_nq`]; both are re-exported here.

#[cfg(not(target_family = "wasm"))]
pub mod line;
#[cfg(target_family = "wasm")]
#[path = "line_web.rs"]
pub mod line;

pub use seismon_net::*;
pub use seismon_net_nq::{
    BlockingMode, FITZQUAKE, FitzQuake, GAME_NAME, NETQUAKE, NetQuake, NqProtocolPlugin, QSocket,
    RMQ, Rmq, connect, protocol_for_version,
};
