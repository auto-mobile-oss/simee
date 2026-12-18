//! `clipboard`: the guest clipboard agent's host side.
//!
//! Both directions carry the same message: a u32 (LE) length and that many bytes of UTF-8. The
//! guest sends its clipboard whenever it changes and blocks reading for host updates; we keep
//! the latest value in [`Clipboard`] and push host-side changes (console, desktop) to every
//! open pipe. Without a service the agent reopens the pipe in a tight loop.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::{HostMsg, PipeCtx, PipeHandler, PipeService};

/// Largest clipboard we accept from the guest (the stock limit is in the same range). The console's
/// line cap fits a `clipboard set-hex` of this many bytes, so a saved clipboard can always go back.
pub const MAX: usize = 16 << 20;

/// Whether the guest has taken what [`Clipboard::set`] queued for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// No guest agent has the pipe open: nothing can be delivered until it connects (and a
    /// connecting agent isn't sent the current text).
    NoGuest,
    /// Queued host-to-guest bytes the transport hasn't yet written into the guest.
    Pending,
    /// Every queued byte has been written into the guest's receive buffers.
    Delivered,
}

impl Delivery {
    /// The console's word for it (`clipboard status`).
    pub fn word(self) -> &'static str {
        match self {
            Delivery::NoGuest => "no-guest",
            Delivery::Pending => "pending",
            Delivery::Delivered => "delivered",
        }
    }
}

/// An open guest pipe and the host-to-guest bytes queued on it that the guest hasn't taken.
struct Listener {
    ctx: PipeCtx,
    outstanding: Arc<AtomicUsize>,
}

#[derive(Default)]
pub struct Clipboard {
    text: Mutex<Vec<u8>>,
    listeners: Mutex<Vec<Listener>>,
}

fn message(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

impl Clipboard {
    pub fn get(&self) -> Vec<u8> {
        self.text.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sets the host clipboard and sends it to the guest.
    pub fn set(&self, data: &[u8]) {
        *self.text.lock().unwrap_or_else(|e| e.into_inner()) = data.to_vec();
        let msg = message(data);
        self.listeners.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| {
            l.outstanding.fetch_add(msg.len(), Ordering::SeqCst);
            l.ctx.send(HostMsg::Data(msg.clone()))
        });
    }

    /// Whether the guest has taken everything [`set`](Self::set) queued: the transport reports
    /// each byte it writes into the guest ([`PipeHandler::guest_took`]). It is when the bytes
    /// reach the guest's receive buffers, a moment before the agent reads them.
    pub fn delivery(&self) -> Delivery {
        let listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        if listeners.is_empty() {
            Delivery::NoGuest
        } else if listeners.iter().any(|l| l.outstanding.load(Ordering::SeqCst) > 0) {
            Delivery::Pending
        } else {
            Delivery::Delivered
        }
    }
}

pub struct ClipboardService {
    pub clipboard: Arc<Clipboard>,
}

impl PipeService for ClipboardService {
    fn open(&self, name: &str, ctx: PipeCtx) -> Option<Box<dyn PipeHandler>> {
        if name != "clipboard" {
            return None;
        }
        let conn = ctx.conn;
        let outstanding = Arc::new(AtomicUsize::new(0));
        self.clipboard.listeners.lock().unwrap_or_else(|e| e.into_inner()).push(Listener { ctx, outstanding: outstanding.clone() });
        Some(Box::new(ClipboardPipe { clipboard: self.clipboard.clone(), conn, outstanding, buf: Vec::new() }))
    }
}

struct ClipboardPipe {
    clipboard: Arc<Clipboard>,
    conn: u64,
    outstanding: Arc<AtomicUsize>,
    buf: Vec<u8>,
}

impl PipeHandler for ClipboardPipe {
    fn guest_data(&mut self, data: &[u8], _to_guest: &mut Vec<u8>) -> bool {
        self.buf.extend_from_slice(data);
        while let [a, b, c, d, ..] = self.buf[..] {
            let end = match emu_pipeframe::length_prefixed(self.buf.len() as u64, u32::from_le_bytes([a, b, c, d]), MAX as u32) {
                emu_pipeframe::Frame::Refused => return false,
                emu_pipeframe::Frame::Partial => break,
                emu_pipeframe::Frame::Complete { end } => end as usize,
            };
            let text: Vec<u8> = self.buf.drain(..end).skip(4).collect();
            *self.clipboard.text.lock().unwrap_or_else(|e| e.into_inner()) = text;
        }
        true
    }

    fn host_msg(&mut self, msg: HostMsg, to_guest: &mut Vec<u8>) -> bool {
        match msg {
            HostMsg::Data(d) => {
                to_guest.extend_from_slice(&d);
                true
            }
            HostMsg::Close | HostMsg::Attach(_) => false,
        }
    }

    fn guest_took(&mut self, n: usize) {
        let _ = self.outstanding.try_update(Ordering::SeqCst, Ordering::SeqCst, |o| Some(o.saturating_sub(n)));
    }

    fn closed(&mut self) {
        let conn = self.conn;
        self.clipboard.listeners.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| l.ctx.conn != conn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_sets_and_host_pushes() {
        let cb = Arc::new(Clipboard::default());
        let svc = ClipboardService { clipboard: cb.clone() };
        let (tx, rx) = std::sync::mpsc::channel();
        let mut p = svc.open("clipboard", PipeCtx { conn: 7, events: tx }).expect("open");
        let msg = message(b"hello");
        let mut out = Vec::new();
        assert!(p.guest_data(&msg[..3], &mut out));
        assert!(cb.get().is_empty(), "partial");
        assert!(p.guest_data(&msg[3..], &mut out));
        assert_eq!(cb.get(), b"hello");
        cb.set(b"from host");
        let crate::pipe::WorkerEvent::Host { conn: 7, msg: HostMsg::Data(d) } = rx.try_recv().expect("pushed") else { panic!("data") };
        assert_eq!(d, message(b"from host"));
        p.closed();
        assert_eq!(cb.delivery(), Delivery::NoGuest, "a closed pipe is no guest");
        cb.set(b"x");
        assert!(rx.try_recv().is_err(), "closed pipes are dropped");
    }

    #[test]
    fn delivery_is_pending_until_the_guest_has_taken_every_queued_byte() {
        let cb = Arc::new(Clipboard::default());
        let svc = ClipboardService { clipboard: cb.clone() };
        assert_eq!(cb.delivery(), Delivery::NoGuest, "no agent has connected");
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut p = svc.open("clipboard", PipeCtx { conn: 1, events: tx }).expect("open");
        assert_eq!(cb.delivery(), Delivery::Delivered, "connected, nothing queued");
        cb.set(b"hello"); // 4 + 5 bytes
        assert_eq!(cb.delivery(), Delivery::Pending);
        p.guest_took(4);
        assert_eq!(cb.delivery(), Delivery::Pending, "part of it");
        cb.set(b"!"); // 5 more
        p.guest_took(5);
        assert_eq!(cb.delivery(), Delivery::Pending, "the second set is still queued");
        p.guest_took(5);
        assert_eq!(cb.delivery(), Delivery::Delivered);
        p.guest_took(99);
        assert_eq!(cb.delivery(), Delivery::Delivered, "never below zero");
        assert_eq!(Delivery::Pending.word(), "pending");
    }

    #[test]
    fn a_second_pipe_must_take_its_copy_too() {
        let cb = Arc::new(Clipboard::default());
        let svc = ClipboardService { clipboard: cb.clone() };
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut a = svc.open("clipboard", PipeCtx { conn: 1, events: tx.clone() }).expect("a");
        let mut b = svc.open("clipboard", PipeCtx { conn: 2, events: tx }).expect("b");
        cb.set(b"x");
        a.guest_took(5);
        assert_eq!(cb.delivery(), Delivery::Pending, "b hasn't taken its copy");
        b.closed();
        assert_eq!(cb.delivery(), Delivery::Delivered, "a pipe that closed no longer holds it up");
    }
}
