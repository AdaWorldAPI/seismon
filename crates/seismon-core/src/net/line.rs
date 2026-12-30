//! A line between a client and a server on different machines: a WebSocket in which each binary
//! message is one message of the game, encoded with the level's protocol.
//!
//! An empty message from the server says that a level starts and that the client has to sign on
//! again.
//!
//! Each line has a thread of its own, so neither end ever waits for the network.

use std::{
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use bevy::prelude::*;
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
use tungstenite::{
    Error, Message, WebSocket,
    handshake::server::{ErrorResponse, Request, Response},
    http::{StatusCode, Uri},
    protocol::WebSocketConfig,
    stream::{MaybeTlsStream, Mode},
};

/// How long the thread waits for the other end before it looks for something to send.
const TURN: Duration = Duration::from_millis(2);

/// An end that takes or says nothing for so long is gone.
const PATIENCE: Duration = Duration::from_secs(5);

/// A client that says nothing for so long is gone. Loading a level takes a while.
const SILENCE: Duration = Duration::from_secs(60);

/// The longest message that a client may send. A server's sign-on message is far longer.
const FROM_CLIENT: usize = 8 * 1024;
const FROM_SERVER: usize = 4 * 1024 * 1024;

/// How many messages may wait for this end to read them. Then the network has to wait.
const WAITING: usize = 256;

/// The most lines that a [`Door`] has open at once, including those that aren't let in yet.
const LINES: usize = 32;

/// One end of a line. It is hung up once every clone is dropped.
#[derive(Clone, Debug, Resource)]
pub struct Line {
    to: Sender<Vec<u8>>,
    from: Receiver<Vec<u8>>,
}

impl Line {
    /// Calls the server at `url`, which starts with `ws://` or `wss://`.
    pub fn call(url: &str) -> io::Result<Line> {
        let bad = |what: &str| io::Error::new(ErrorKind::InvalidInput, what.to_owned());
        let uri = url.parse::<Uri>().map_err(|_| bad("not an address"))?;
        let mode = match uri.scheme_str() {
            Some("ws") => Mode::Plain,
            Some("wss") => Mode::Tls,
            _ => return Err(bad("the address should start with ws:// or wss://")),
        };
        let host = uri.host().ok_or_else(|| bad("the address has no host"))?;
        let port = uri.port_u16().unwrap_or(if matches!(mode, Mode::Tls) { 443 } else { 80 });

        let mut last = bad("the host has no address");
        for addr in (host.trim_matches(['[', ']']), port).to_socket_addrs()? {
            let stream = match TcpStream::connect_timeout(&addr, PATIENCE) {
                Ok(stream) => stream,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            prepare(&stream)?;
            let (socket, _) =
                tungstenite::client_tls_with_config(url, stream, Some(limited(FROM_SERVER)), None)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            let tcp = match socket.get_ref() {
                MaybeTlsStream::Plain(tcp) => tcp,
                MaybeTlsStream::Rustls(tls) => tls.get_ref(),
                _ => return Err(io::Error::other("unknown kind of connection")),
            };
            tcp.set_read_timeout(Some(TURN))?;
            let (line, far) = pair();
            thread::Builder::new()
                .name("Line to a server".into())
                .spawn(move || carry(socket, &far, None))?;
            return Ok(line);
        }
        Err(last)
    }

    /// Sends a message, and returns whether the line is still there.
    pub fn send(&self, message: Vec<u8>) -> bool {
        self.to.send(message).is_ok()
    }

    /// The next message, if there is one.
    pub fn recv(&self) -> Result<Vec<u8>, TryRecvError> {
        self.from.try_recv()
    }
}

/// The end of a line that its thread holds.
struct Far {
    to: Sender<Vec<u8>>,
    from: Receiver<Vec<u8>>,
}

fn pair() -> (Line, Far) {
    let (to, far_from) = unbounded();
    let (far_to, from) = bounded(WAITING);
    (Line { to, from }, Far { to: far_to, from: far_from })
}

fn limited(size: usize) -> WebSocketConfig {
    WebSocketConfig::default().max_message_size(Some(size)).max_frame_size(Some(size))
}

fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))
}

fn timed_out(e: &Error) -> bool {
    matches!(e, Error::Io(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

/// Carries messages both ways until either end hangs up, or the other end has been silent for
/// `patience`.
fn carry<S: Read + Write>(mut socket: WebSocket<S>, far: &Far, patience: Option<Duration>) {
    let mut heard = Instant::now();
    loop {
        loop {
            match far.from.try_recv() {
                Ok(message) => {
                    if socket.write(Message::Binary(message.into())).is_err() {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let _ = socket.close(None);
                    let _ = socket.flush();
                    return;
                }
            }
        }
        // Writing waits up to `PATIENCE`, so an end that takes nothing is an error here too.
        if socket.flush().is_err() {
            return;
        }
        match socket.read() {
            Ok(message) => {
                heard = Instant::now();
                match message {
                    Message::Binary(bytes) => {
                        if far.to.send(bytes.to_vec()).is_err() {
                            return;
                        }
                    }
                    Message::Close(_) => return,
                    _ => {}
                }
            }
            Err(e) if timed_out(&e) => {
                if patience.is_some_and(|patience| heard.elapsed() > patience) {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// Where clients from other machines come in.
#[derive(Debug)]
pub struct Door {
    arrivals: Receiver<Line>,
    address: SocketAddr,
}

impl Door {
    /// Listens on `address` for as long as the process runs.
    ///
    /// With a `key`, only clients that call `ws://address/key` are let in.
    pub fn open(address: impl ToSocketAddrs, key: Option<String>) -> io::Result<Door> {
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let (tell, arrivals) = bounded(LINES);
        let path = Arc::new(key.map(|key| format!("/{key}")));
        let open = Arc::new(AtomicUsize::new(0));

        thread::Builder::new().name("Door".into()).spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    // E.g. too many open files. Don't spin until that is over.
                    thread::sleep(TURN);
                    continue;
                };
                if open.fetch_add(1, Ordering::Relaxed) >= LINES {
                    open.fetch_sub(1, Ordering::Relaxed);
                    continue;
                }
                let (tell, path, held) = (tell.clone(), path.clone(), open.clone());
                let spawned =
                    thread::Builder::new().name("Line to a client".into()).spawn(move || {
                        let _ = let_in(stream, path.as_deref(), &tell);
                        held.fetch_sub(1, Ordering::Relaxed);
                    });
                if spawned.is_err() {
                    open.fetch_sub(1, Ordering::Relaxed);
                }
            }
        })?;

        Ok(Door { arrivals, address })
    }

    /// The address that it listens on.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The next client that came in, if there is one.
    pub fn arrival(&self) -> Option<Line> {
        self.arrivals.try_recv().ok()
    }
}

/// Compares every byte, so that the time it takes doesn't tell how much was right.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

fn let_in(stream: TcpStream, path: Option<&str>, tell: &Sender<Line>) -> io::Result<()> {
    prepare(&stream)?;
    let check = |request: &Request, response: Response| match path {
        Some(path) if !same(request.uri().path(), path) => {
            let mut refused = ErrorResponse::new(None);
            *refused.status_mut() = StatusCode::NOT_FOUND;
            Err(refused)
        }
        _ => Ok(response),
    };
    let socket = tungstenite::accept_hdr_with_config(stream, check, Some(limited(FROM_CLIENT)))
        .map_err(|e| io::Error::other(e.to_string()))?;
    socket.get_ref().set_read_timeout(Some(TURN))?;
    let (line, far) = pair();
    if tell.try_send(line).is_ok() {
        carry(socket, &far, Some(SILENCE));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(value) = ready() {
                return value;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            thread::sleep(TURN);
        }
    }

    fn gone(line: &Line) -> Option<()> {
        matches!(line.recv(), Err(TryRecvError::Disconnected)).then_some(())
    }

    #[test]
    fn messages_go_both_ways_in_order_and_hanging_up_is_noticed() {
        let door = Door::open("127.0.0.1:0", None).unwrap();
        let client = Line::call(&format!("ws://{}", door.address())).unwrap();
        let server = wait("arrives", || door.arrival());

        let long = vec![7; 300_000];
        for message in [vec![1], vec![], long.clone()] {
            assert!(server.send(message));
        }
        for message in [vec![1], vec![], long] {
            assert_eq!(wait("server to client", || client.recv().ok()), message);
        }
        assert!(client.send(vec![2, 3]));
        assert_eq!(wait("client to server", || server.recv().ok()), [2, 3]);

        drop(client);
        wait("hung up", || gone(&server));
    }

    #[test]
    fn a_message_that_is_too_long_ends_the_line() {
        let door = Door::open("127.0.0.1:0", None).unwrap();
        let client = Line::call(&format!("ws://{}", door.address())).unwrap();
        let server = wait("arrives", || door.arrival());
        client.send(vec![0; FROM_CLIENT + 1]);
        wait("server ends it", || gone(&server));
        wait("client notices", || gone(&client));
    }

    #[test]
    fn only_who_knows_the_key_is_let_in() {
        let door = Door::open("127.0.0.1:0", Some("open-sesame".into())).unwrap();
        for path in ["", "/", "/open-sesam", "/open-sesame/", "/OPEN-SESAME"] {
            assert!(Line::call(&format!("ws://{}{path}", door.address())).is_err(), "{path}");
        }
        assert!(door.arrival().is_none());
        let _client = Line::call(&format!("ws://{}/open-sesame", door.address())).unwrap();
        wait("arrives", || door.arrival());
    }

    #[test]
    fn a_wrong_address_is_an_error() {
        for url in ["", "localhost:26000", "http://localhost", "ws://"] {
            assert!(Line::call(url).is_err(), "{url}");
        }
    }
}
