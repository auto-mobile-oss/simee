//! A pollable wakeup between threads: one end rings, the other is polled with the sockets a
//! thread waits on (`rustix::event::poll`, which is `WSAPoll` on Windows) and drained when it
//! reads ready.
//!
//! A thread that sleeps in `poll` over host sockets needs something the rest of the process can
//! touch to wake it. On unix that is a `UnixStream` pair; Windows has no socket pair and
//! `WSAPoll` waits on sockets only, so there it is a pair of connected loopback TCP streams.
//! Dropping the [`Waker`] makes the [`Wakeup`] read ready for good (end of stream): the
//! shutdown signal a thread sleeping with no timeout needs.
//!
//! This is the portable wakeup. The Linux-only device backends keep their eventfds
//! (`vhost_user`, `vfio_user`, KVM's ioeventfd): those protocols pass eventfds between
//! processes and have no Windows peer.
use std::io::{self, Read, Write};

#[cfg(unix)]
use std::os::unix::net::UnixStream as Stream;

#[cfg(windows)]
use std::net::TcpStream as Stream;

/// The ringing end. Cheap to share by reference; it never blocks.
pub struct Waker(Stream);

/// The polled end: ready to read while rung and not yet drained, and for good once the
/// [`Waker`] is gone.
pub struct Wakeup(Stream);

/// A connected, non-blocking waker and wakeup.
pub fn pair() -> io::Result<(Waker, Wakeup)> {
    let (a, b) = streams()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((Waker(a), Wakeup(b)))
}

#[cfg(unix)]
fn streams() -> io::Result<(Stream, Stream)> {
    Stream::pair()
}

#[cfg(windows)]
fn streams() -> io::Result<(Stream, Stream)> {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let ring = Stream::connect(listener.local_addr()?)?;
    // Something else on the host can connect to the port before us: only our own end counts.
    let me = ring.local_addr()?;
    loop {
        let (bell, from) = listener.accept()?;
        if from == me {
            ring.set_nodelay(true)?;
            bell.set_nodelay(true)?;
            return Ok((ring, bell));
        }
    }
}

impl Waker {
    /// Rings. A full buffer means a ring is already pending, so a failed write is no loss.
    pub fn ring(&self) {
        let _ = (&self.0).write(&[1]);
    }
}

impl Wakeup {
    /// Takes every pending ring.
    pub fn drain(&self) {
        let mut b = [0u8; 256];
        while matches!((&self.0).read(&mut b), Ok(n) if n > 0) {}
    }
}

#[cfg(unix)]
impl std::os::fd::AsFd for Wakeup {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(windows)]
impl std::os::windows::io::AsSocket for Wakeup {
    fn as_socket(&self) -> std::os::windows::io::BorrowedSocket<'_> {
        self.0.as_socket()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustix::event::{PollFd, PollFlags, Timespec};

    use super::*;

    fn ready(b: &Wakeup, wait_ms: i64) -> bool {
        let t = Timespec { tv_sec: wait_ms / 1000, tv_nsec: (wait_ms % 1000 * 1_000_000) as _ };
        let mut fds = [PollFd::new(b, PollFlags::IN)];
        rustix::event::poll(&mut fds, Some(&t)).expect("poll");
        !fds[0].revents().is_empty()
    }

    #[test]
    fn a_ring_wakes_a_poll_and_a_drain_quiets_it() {
        let (d, b) = pair().expect("pair");
        assert!(!ready(&b, 10), "nothing rung");
        d.ring();
        d.ring();
        assert!(ready(&b, 1000), "rung");
        b.drain();
        assert!(!ready(&b, 10), "drained");
        d.ring();
        assert!(ready(&b, 1000), "rings again after a drain");
    }

    #[test]
    fn dropping_the_waker_wakes_the_wakeup_for_good() {
        let (d, b) = pair().expect("pair");
        drop(d);
        assert!(ready(&b, 1000));
        b.drain();
        assert!(ready(&b, 1000), "end of stream stays ready");
    }

    #[test]
    fn a_thread_asleep_in_poll_wakes_on_a_ring() {
        let (d, b) = pair().expect("pair");
        let t = std::thread::spawn(move || {
            let mut fds = [PollFd::new(&b, PollFlags::IN)];
            rustix::event::poll(&mut fds, None).expect("poll");
            b.drain();
        });
        std::thread::sleep(Duration::from_millis(50));
        d.ring();
        t.join().expect("woken");
    }

    #[test]
    fn many_rings_never_block_the_ringer() {
        let (d, _b) = pair().expect("pair");
        for _ in 0..300_000 {
            d.ring();
        }
    }
}
