//! A child's stdout and stderr read to EOF within a deadline (#1082): a program in a wedged
//! device can hang, and a caller holding a lock across it must get the lock back.

use std::io::Read;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Reads `out` and `err` to EOF, each on its own thread: both, or `None` when `timeout` passes
/// first (no timeout waits for EOF). After `None` the caller ends the writers (kills the child);
/// the threads then finish on their own.
pub fn read_both<O, E>(out: O, err: E, timeout: Option<Duration>) -> Option<std::io::Result<(Vec<u8>, Vec<u8>)>>
where
    O: Read + Send + 'static,
    E: Read + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let reader = |mut r: Box<dyn Read + Send>, which: usize, tx: mpsc::Sender<(usize, std::io::Result<Vec<u8>>)>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let read = r.read_to_end(&mut buf).map(|_| buf);
            tx.send((which, read)).ok();
        })
    };
    reader(Box::new(out), 0, tx.clone());
    reader(Box::new(err), 1, tx);
    let deadline = timeout.map(|t| Instant::now() + t);
    let mut got: [Option<Vec<u8>>; 2] = [None, None];
    for _ in 0..2 {
        let (which, read) = match deadline {
            Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())).ok()?,
            None => rx.recv().ok()?,
        };
        match read {
            Ok(buf) => got[which] = Some(buf),
            Err(e) => return Some(Err(e)),
        }
    }
    let [out, err] = got;
    Some(Ok((out.unwrap_or_default(), err.unwrap_or_default())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pipe whose writer never writes or closes: a child that hangs.
    struct Hangs(mpsc::Receiver<()>);

    impl Read for Hangs {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            self.0.recv().ok();
            Ok(0)
        }
    }

    #[test]
    fn a_reader_that_hangs_times_out_and_the_rest_returns() {
        let (end, rx) = mpsc::channel();
        let started = Instant::now();
        assert!(read_both(&b"out"[..], Hangs(rx), Some(Duration::from_millis(50))).is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
        // Killing the child ends the writer; the thread finishes.
        drop(end);
    }

    #[test]
    fn both_streams_come_back_in_place() {
        let (out, err) = read_both(&b"out"[..], &b"err"[..], Some(Duration::from_secs(5))).expect("in time").expect("read");
        assert_eq!((out.as_slice(), err.as_slice()), (&b"out"[..], &b"err"[..]));
        let (out, _) = read_both(&b"x"[..], &b""[..], None).expect("no deadline").expect("read");
        assert_eq!(out, b"x");
    }
}
