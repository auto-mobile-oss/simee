//! `record_calls {touches: true}` (#2521): the device's own touch screen and keys followed on a thread
//! (`getevent -lt`), with the screen read between touches, so [`sim_plan::touches`] can say what each one
//! was on. Android only: a simulator has no touch screen but the host's.

use std::io::{BufRead, BufReader};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;
use sim_android::Android;
use sim_android::logcat::LogcatHandle;
use sim_core::a11y::wire::ObserveFrame;
use sim_core::input_nodes::{live_touch_node, parse_touch_nodes};
use sim_plan::touches::{Done, Touches};

use crate::android_fault::Shell;

/// How often the screen is read while no finger is down; a slow read makes it five times itself.
const LOOK: Duration = Duration::from_millis(400);
const TICK: Duration = Duration::from_millis(50);

/// What the thread does with what it finds, and what it asks.
pub(crate) trait Desk {
    /// The screen now.
    fn look(&mut self) -> Result<ObserveFrame, String>;
    /// Whether a call is driving the device.
    fn busy(&self) -> bool;
    fn keep(&self, done: Vec<Done>);
}

/// The thread that follows a device's touches; it ends with [`Follow::stop`].
pub(crate) struct Follow {
    input: LogcatHandle,
    thread: JoinHandle<()>,
}

impl Follow {
    /// `desk` is made on the thread that uses it: a session stays on its own thread.
    pub(crate) fn start<D: Desk>(android: &Android, device: &str, desk: impl FnOnce() -> D + Send + 'static) -> Result<Follow, String> {
        let d = android.device(device)?;
        let adb = d.adb(android)?;
        let ask = |words: &[&str]| -> Result<String, String> {
            let argv: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
            adb.run(&argv).map(|(out, _)| out)
        };
        let nodes = parse_touch_nodes(&ask(&["getevent", "-lp"])?);
        let node = live_touch_node(&nodes, &ask(&["dumpsys", "input"])?).ok_or("this device has no touch screen to record")?.clone();
        let stream = adb.input_stream()?;
        let (send, lines) = channel();
        let reader = stream.reader;
        std::thread::Builder::new()
            .name("simee-touch-lines".into())
            .spawn(move || {
                for line in BufReader::new(reader).split(b'\n').map_while(Result::ok) {
                    if send.send(String::from_utf8_lossy(&line).trim_end().to_owned()).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let thread = std::thread::Builder::new()
            .name("simee-touches".into())
            .spawn(move || follow(Touches::new(node), &lines, desk()))
            .map_err(|e| e.to_string())?;
        Ok(Follow { input: stream.handle, thread })
    }

    /// Ends the stream and waits for what was under way to be kept.
    pub(crate) fn stop(self) {
        self.input.stop();
        if self.thread.join().is_err() {
            sim_core::serve_log::warn("sim_api", "simee: the thread recording touches panicked");
        }
    }

    /// Whether the device's events stopped coming on their own.
    pub(crate) fn ended(&self) -> bool {
        self.thread.is_finished()
    }
}

fn follow(mut touches: Touches, lines: &Receiver<String>, mut desk: impl Desk) {
    let (mut last_line, mut looked) = (Instant::now(), None::<Instant>);
    let (mut every, mut complained) = (LOOK, false);
    loop {
        let open = match lines.recv_timeout(TICK) {
            Ok(line) => {
                last_line = Instant::now();
                touches.mute(desk.busy());
                desk.keep(touches.line(&line));
                continue;
            }
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => false,
        };
        let idle = last_line.elapsed();
        desk.keep(touches.idle(u64::try_from(idle.as_millis()).unwrap_or(u64::MAX)));
        // Read before a touch, never under a finger, and once more at the end for the text just typed.
        if touches.stale() && (!open || idle >= TICK) || (open && touches.lifted() && looked.is_none_or(|t| t.elapsed() >= every)) {
            let began = Instant::now();
            match desk.look() {
                Ok(frame) => touches.frame(frame),
                Err(e) if !complained => {
                    complained = true;
                    desk.keep(vec![Done::Left(format!("a screen couldn't be read, so touches on it are points: {e}"))]);
                }
                Err(_) => {}
            }
            every = LOOK.max(began.elapsed() * 5);
            looked = Some(Instant::now());
        }
        if !open {
            desk.keep(touches.finish());
            return;
        }
    }
}

/// A session of its own on the device, for the reads between touches.
pub(crate) struct Reads {
    pub(crate) session: crate::methods::Session,
    pub(crate) device: String,
}

impl Reads {
    pub(crate) fn look(&mut self) -> Result<ObserveFrame, String> {
        let frame = crate::methods::dispatch(&mut self.session, "observe", &json!({"device": self.device}))?;
        crate::by_selector::parsed(&frame)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Fake {
        kept: Arc<Mutex<Vec<Done>>>,
    }

    impl Desk for Fake {
        fn look(&mut self) -> Result<ObserveFrame, String> {
            Err("no screen".into())
        }
        fn busy(&self) -> bool {
            false
        }
        fn keep(&self, done: Vec<Done>) {
            self.kept.lock().unwrap().extend(done);
        }
    }

    /// A stream that closes ends the thread, and a screen that can't be read is said once.
    #[test]
    fn it_ends_with_the_stream_and_says_what_it_missed() {
        let node = parse_touch_nodes(
            "add device 1: /dev/input/event0\n  name:     \"touch\"\n  events:\n    ABS (0003): ABS_MT_POSITION_X     : value 0, min 0, max 99, fuzz 0, flat 0, resolution 0\n                ABS_MT_POSITION_Y     : value 0, min 0, max 199, fuzz 0, flat 0, resolution 0\n",
        )
        .remove(0);
        let (send, lines) = channel();
        let kept = Arc::new(Mutex::new(Vec::new()));
        for l in [
            "EV_ABS ABS_MT_TRACKING_ID 00000000",
            "EV_ABS ABS_MT_POSITION_X 00000005",
            "EV_ABS ABS_MT_POSITION_Y 00000005",
            "EV_SYN SYN_REPORT 00000000",
            "EV_ABS ABS_MT_TRACKING_ID ffffffff",
            "EV_SYN SYN_REPORT 00000000",
        ] {
            send.send(format!("[ 1.000000] /dev/input/event0: {l}")).unwrap();
        }
        drop(send);
        follow(Touches::new(node), &lines, Fake { kept: kept.clone() });
        let kept = kept.lock().unwrap();
        let said = |what: &str| kept.iter().filter(|d| matches!(d, Done::Left(w) if w.contains(what))).count();
        assert_eq!((said("before the first look"), said("couldn't be read"), kept.len()), (1, 1, 2), "{kept:?}");
    }
}
