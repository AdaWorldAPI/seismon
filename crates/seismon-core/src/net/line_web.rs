//! A client's end of a line in a web page, where there are no threads: the browser carries the
//! messages, and a task passes them on. See `line.rs` for what goes over it.

use std::{cell::RefCell, io, rc::Rc};

use bevy::prelude::*;
use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
    future::{Either, select},
};
use wasm_bindgen::{JsCast as _, prelude::Closure};
use web_sys::{BinaryType, MessageEvent, WebSocket, js_sys};

/// One end of a line. It is hung up once every clone is dropped.
#[derive(Clone, Debug, Resource)]
pub struct Line {
    to: mpsc::UnboundedSender<Vec<u8>>,
    from: Receiver<Vec<u8>>,
}

impl Line {
    /// Calls the server at `url`, which starts with `ws://` or `wss://`.
    ///
    /// Whether it answers is only known later: if it doesn't, the line is hung up.
    pub fn call(url: &str) -> io::Result<Line> {
        let socket = WebSocket::new(url)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the browser refuses it"))?;
        socket.set_binary_type(BinaryType::Arraybuffer);
        let (to, outgoing) = mpsc::unbounded();
        let (incoming, from) = unbounded();
        wasm_bindgen_futures::spawn_local(carry(socket, outgoing, incoming));
        Ok(Line { to, from })
    }

    /// Sends a message, and returns whether the line is still there.
    pub fn send(&self, message: Vec<u8>) -> bool {
        self.to.unbounded_send(message).is_ok()
    }

    /// The next message, if there is one.
    pub fn recv(&self) -> Result<Vec<u8>, TryRecvError> {
        self.from.try_recv()
    }
}

/// Carries messages both ways until either end hangs up.
async fn carry(
    socket: WebSocket,
    mut outgoing: mpsc::UnboundedReceiver<Vec<u8>>,
    incoming: crossbeam_channel::Sender<Vec<u8>>,
) {
    let (tell_open, open) = oneshot::channel::<()>();
    let (tell_closed, mut closed) = oneshot::channel::<()>();

    let mut tell_open = Some(tell_open);
    let on_open = Closure::<dyn FnMut()>::new(move || {
        tell_open.take().map(|tell| tell.send(()));
    });
    // Dropped once it is closed, so that whoever listens finds out after the last message.
    let incoming = Rc::new(RefCell::new(Some(incoming)));
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new({
        let incoming = incoming.clone();
        move |event: MessageEvent| {
            if let Ok(buffer) = event.data().dyn_into::<js_sys::ArrayBuffer>()
                && let Some(incoming) = &*incoming.borrow()
            {
                let _ = incoming.send(js_sys::Uint8Array::new(&buffer).to_vec());
            }
        }
    });
    let mut tell_closed = Some(tell_closed);
    let on_close = Closure::<dyn FnMut()>::new(move || {
        incoming.borrow_mut().take();
        tell_closed.take().map(|tell| tell.send(()));
    });
    socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    // An error is always followed by this.
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));

    if let Either::Left((Ok(()), _)) = select(open, &mut closed).await {
        while let Either::Left((Some(message), _)) = select(outgoing.next(), &mut closed).await {
            if socket.send_with_u8_array(&message).is_err() {
                break;
            }
        }
    }

    socket.set_onopen(None);
    socket.set_onmessage(None);
    socket.set_onclose(None);
    let _ = socket.close();
}
