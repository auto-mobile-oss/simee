//! The scanner's connection to the simulator service (#5898): a service that is slow at launch, or
//! goes away later, is asked again with growing pauses instead of once.
//!
//! A connect can block for its whole deadline (`sim_coresim::CONNECT_WITHIN`, 120 s) and its objects stay
//! on the thread that made them, so [`Link`] has a thread of its own ask first (`probe`) and opens
//! the scanner's connection (`open`) only once that answered; until then a scan lists what there is
//! without it, AVDs included. One probe runs at a time, however many scans go by, and a call the
//! service itself still holds refuses the next one at once (`IfStuck::Refuse`), so nothing piles up.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::time::{Duration, Instant};

use crate::scan::{ScanCause, ScanError};

/// How long the first scan waits for the service: it mostly answers well within it, and the first
/// list then has every device.
const FIRST: Duration = Duration::from_secs(3);

/// The pause after a failed connect, doubled after each further one up to [`LONGEST`].
const SHORTEST: Duration = Duration::from_secs(2);
const LONGEST: Duration = Duration::from_secs(60);

/// The longest pause while the service only hasn't answered: a connect it still holds refuses the
/// next one without reaching it, so asking costs nothing and the list fills soon after it answers. Also
/// while nothing has made the device set: seeing that takes one look at its directory.
const LONGEST_WAITING: Duration = Duration::from_secs(10);

/// What the window says while the service hasn't answered.
pub const WAITING: &str =
    "Apple's simulator service hasn't answered yet. It can take a few minutes after a restart or an Xcode update; simee keeps trying.";

type Probe = Arc<dyn Fn() -> Result<(), ScanError> + Send + Sync>;

/// The connection, or where getting one stands.
pub struct Link<C> {
    probe: Probe,
    open: Box<dyn Fn() -> Result<C, ScanError>>,
    connected: Option<C>,
    /// The probe that is running.
    asking: Option<Receiver<Result<(), ScanError>>>,
    /// The last failure, the pause it earned and when it is over.
    failed: Option<(ScanError, Duration, Instant)>,
    first: Duration,
}

impl<C> Link<C> {
    pub fn new(
        probe: impl Fn() -> Result<(), ScanError> + Send + Sync + 'static,
        open: impl Fn() -> Result<C, ScanError> + 'static,
    ) -> Link<C> {
        Link { probe: Arc::new(probe), open: Box::new(open), connected: None, asking: None, failed: None, first: FIRST }
    }

    #[cfg(test)]
    pub fn first(mut self, first: Duration) -> Link<C> {
        self.first = first;
        self
    }

    /// The connection for a scan at `now`, or why there is none. `asked` (Refresh, or anything else
    /// that asked for the scan) tries at once instead of waiting out the pause. An answer unparks
    /// the calling thread, so the scanner lists again without waiting for its next turn.
    pub fn get(&mut self, now: Instant, asked: bool) -> Result<&C, ScanError> {
        if self.connected.is_none() {
            self.advance(now, asked)?;
        }
        self.connected.as_ref().ok_or_else(waiting)
    }

    /// The service failed a call on this connection: connect again, as after a failed connect.
    pub fn lost(&mut self, why: ScanError, now: Instant) {
        self.connected = None;
        self.fail(why, now);
    }

    fn advance(&mut self, now: Instant, asked: bool) -> Result<(), ScanError> {
        if self.asking.is_none() {
            if let Some((why, _, until)) = &self.failed
                // A host with no simulators won't get any.
                && (why.cause == ScanCause::NoIos || (!asked && now < *until))
            {
                return Err(why.clone());
            }
            self.asking = Some(ask(self.probe.clone())?);
        }
        let Some(answer) = &self.asking else { return Err(waiting()) };
        let first = std::mem::take(&mut self.first);
        let answered = match first.is_zero() {
            true => answer.try_recv().map_err(|e| e == TryRecvError::Empty),
            false => answer.recv_timeout(first).map_err(|e| e == RecvTimeoutError::Timeout),
        };
        let connected = match answered {
            // A failure that isn't the service being slow stays said while it is tried again.
            Err(true) => return Err(self.failed.as_ref().map_or_else(waiting, |(why, ..)| why.clone())),
            Err(false) => Err(ScanError::other("the connection to the simulator service ended without an answer")),
            Ok(answer) => answer.and_then(|()| (self.open)()),
        };
        self.asking = None;
        match connected {
            Ok(c) => {
                self.connected = Some(c);
                self.failed = None;
                Ok(())
            }
            Err(why) => {
                self.fail(why.clone(), now);
                Err(why)
            }
        }
    }

    fn fail(&mut self, why: ScanError, now: Instant) {
        let longest = if matches!(why.cause, ScanCause::Waiting | ScanCause::NoSet) { LONGEST_WAITING } else { LONGEST };
        let pause = self.failed.as_ref().map_or(SHORTEST, |(_, last, _)| (*last * 2).min(longest));
        self.failed = Some((why, pause, now + pause));
    }
}

pub fn waiting() -> ScanError {
    ScanError::new(ScanCause::Waiting, WAITING)
}

/// Runs `probe` on a thread of its own, which unparks the calling one when it has answered.
fn ask(probe: Probe) -> Result<Receiver<Result<(), ScanError>>, ScanError> {
    let (tx, rx) = channel();
    let scanner = std::thread::current();
    std::thread::Builder::new()
        .name("simee-connect".into())
        .spawn(move || {
            let _ = tx.send(probe());
            scanner.unpark();
        })
        .map_err(|e| ScanError::other(format!("connecting to the simulator service: {e}")))?;
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{Sender, SyncSender, sync_channel};

    use super::*;

    /// A service that answers each connect when the test says what.
    fn service() -> (Link<&'static str>, Sender<Result<(), ScanError>>, Arc<AtomicUsize>) {
        let (tx, rx) = channel();
        let (rx, asked) = (Mutex::new(rx), Arc::new(AtomicUsize::new(0)));
        let n = asked.clone();
        let probe = move || {
            n.fetch_add(1, Ordering::SeqCst);
            rx.lock().expect("one at a time").recv().unwrap_or_else(|_| Err(ScanError::other("the test ended")))
        };
        (Link::new(probe, || Ok("devices")).first(Duration::ZERO), tx, asked)
    }

    /// What `link` says once the probe's answer has arrived.
    fn settled(link: &mut Link<&'static str>, now: Instant) -> Result<&'static str, ScanError> {
        while link.asking.is_some() {
            let said = link.get(now, false).copied();
            if link.asking.is_none() {
                return said;
            }
            std::thread::park_timeout(Duration::from_millis(5));
        }
        link.get(now, false).copied()
    }

    #[test]
    fn a_service_that_hangs_is_asked_once_and_used_when_it_answers() {
        let (mut link, answer, asked) = service();
        let t = Instant::now();
        for i in 0..50 {
            let e = link.get(t + Duration::from_secs(i * 10), i % 2 == 0).expect_err("no answer yet");
            assert_eq!((e.cause, e.message.as_str()), (ScanCause::Waiting, WAITING));
        }
        answer.send(Ok(())).expect("the probe waits");
        assert_eq!(settled(&mut link, t), Ok("devices"));
        assert_eq!(asked.load(Ordering::SeqCst), 1, "50 scans and Refreshes, one connect");
        assert_eq!(link.get(t, true).copied(), Ok("devices"), "kept");
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_connect_is_tried_again_after_growing_pauses_or_when_asked() {
        let (mut link, answer, asked) = service();
        let mut now = Instant::now();
        for (tries, pause) in [2, 4, 8, 16, 32, 60, 60].into_iter().enumerate() {
            answer.send(Err(ScanError::other("no"))).expect("send");
            let _ = link.get(now, false);
            assert_eq!(settled(&mut link, now), Err(ScanError::other("no")));
            assert_eq!(asked.load(Ordering::SeqCst), tries + 1);
            assert_eq!(link.get(now + Duration::from_secs(pause) - Duration::from_millis(1), false), Err(ScanError::other("no")));
            assert!(link.asking.is_none(), "still in the {pause} s pause");
            now += Duration::from_secs(pause);
        }
        // Asked for in the pause: tried at once, and what was wrong stays said meanwhile.
        let _ = link.get(now, false);
        answer.send(Err(ScanError::other("no"))).expect("send");
        assert!(settled(&mut link, now).is_err());
        assert_eq!(link.get(now, true), Err(ScanError::other("no")));
        assert!(link.asking.is_some());
        answer.send(Ok(())).expect("send");
        assert_eq!(settled(&mut link, now), Ok("devices"));
        // Lost later: connected again, from the shortest pause.
        link.lost(ScanError::other("gone"), now);
        assert_eq!(link.get(now, false), Err(ScanError::other("gone")));
        let _ = link.get(now + SHORTEST, false);
        answer.send(Ok(())).expect("send");
        assert_eq!(settled(&mut link, now + SHORTEST), Ok("devices"));
    }

    /// A connect that ran out its time and is still stuck: refused at once each time it is asked again.
    #[test]
    fn a_stuck_service_is_asked_at_least_every_ten_seconds() {
        let (mut link, answer, _) = service();
        let mut now = Instant::now();
        for pause in [2, 4, 8, 10, 10] {
            answer.send(Err(waiting())).expect("send");
            let _ = link.get(now, false);
            assert_eq!(settled(&mut link, now), Err(waiting()));
            assert!(link.get(now + Duration::from_secs(pause) - Duration::from_millis(1), false).is_err() && link.asking.is_none());
            now += Duration::from_secs(pause);
        }
        answer.send(Ok(())).expect("send");
        let _ = link.get(now, false);
        assert_eq!(settled(&mut link, now), Ok("devices"));
    }

    /// Something else (the CLI) may make the set: the list shows its simulators soon after.
    #[test]
    fn a_set_not_made_yet_is_looked_for_every_ten_seconds() {
        let (mut link, answer, _) = service();
        let mut now = Instant::now();
        for pause in [2, 4, 8, 10, 10] {
            answer.send(Err(ScanError::new(ScanCause::NoSet, "not made"))).expect("send");
            let _ = link.get(now, false);
            assert_eq!(settled(&mut link, now).expect_err("not made").cause, ScanCause::NoSet);
            now += Duration::from_secs(pause);
        }
        answer.send(Ok(())).expect("send");
        let _ = link.get(now, false);
        assert_eq!(settled(&mut link, now), Ok("devices"));
    }

    #[test]
    fn a_host_with_no_simulators_is_asked_once() {
        let (mut link, answer, asked) = service();
        answer.send(Err(ScanError::new(ScanCause::NoIos, "needs a Mac"))).expect("send");
        let _ = link.get(Instant::now(), false);
        assert_eq!(settled(&mut link, Instant::now()).expect_err("none").cause, ScanCause::NoIos);
        assert_eq!(link.get(Instant::now() + LONGEST * 9, true).expect_err("none").cause, ScanCause::NoIos);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    /// The first scan gives the service a moment, so a list that opens at once has every device.
    #[test]
    fn the_first_scan_waits_a_moment_for_the_answer() {
        let (go, wait): (SyncSender<()>, _) = sync_channel(1);
        let wait = Mutex::new(wait);
        let probe = move || wait.lock().expect("one").recv().map_err(|e| ScanError::other(e.to_string()));
        let mut link = Link::new(probe, || Ok(1)).first(Duration::from_secs(60));
        go.send(()).expect("send");
        assert_eq!(link.get(Instant::now(), false).copied(), Ok(1));
    }
}
