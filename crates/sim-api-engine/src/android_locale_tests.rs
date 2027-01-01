use sim_api_android::android_fault::Shell;
use sim_core::backend::Requested;
use std::cell::Cell;
use std::time::Duration;

use serde_json::json;
use sim_api_android::android_locale::testing::{Fake, Guest};
use sim_api_android::android_locale::*;

/// #4524: a watch open while `locale` restarts the framework keeps delivering, with the server
/// told of the restart or not: it follows the server to its replacement once, and nothing stops
/// that replacement when the call goes on to wait for the locales.
#[test]
fn an_open_watch_keeps_delivering_through_a_locale_restart() {
    use crate::observe::{Change, Stream};
    use crate::observe_handoff::Resuming;
    use crate::observe_handoff::tests::{Device, Step, label, serial};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    /// The guest, polling the watch before each command that follows the restart, and telling
    /// the server (when it can be told) that the framework died.
    struct Polling<'a> {
        guest: &'a Guest,
        stream: &'a Mutex<Resuming<crate::observe_handoff::tests::FakeWatch>>,
        device: &'a Device,
        told: bool,
        restarted: Cell<bool>,
        polled: &'a Mutex<Vec<Result<Option<Change>, String>>>,
    }
    impl Shell for Polling<'_> {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            if self.restarted.get() {
                let got = self.stream.lock().expect("lock").next(Duration::from_millis(20));
                self.polled.lock().expect("lock").push(got);
            }
            let out = self.guest.run(argv);
            if argv.join(" ") == "am restart" {
                self.restarted.set(true);
                if self.told {
                    self.device.send(Step::Fail("the UI server's watch failed (restarted): system_server restarted".into()));
                }
            }
            out
        }
        fn root_prefix(&self) -> Result<Vec<String>, String> {
            self.guest.root_prefix()
        }
    }

    for told in [true, false] {
        let device = Device::default();
        *device.label.lock().expect("lock") = "before".into();
        let on = Arc::new(AtomicU32::new(1));
        let marked = Arc::new(Mutex::new(Vec::<u32>::new()));
        let stream = {
            let (device, on, marked) = (device.clone(), on.clone(), marked.clone());
            let reopen = {
                let (device, on) = (device.clone(), on.clone());
                move |_: &AtomicBool| {
                    on.fetch_add(1, Ordering::SeqCst);
                    device.open()
                }
            };
            Resuming::new(device.open().expect("watch"), &serial("locale"), Box::new(reopen))
                .after_restart(Box::new(move || marked.lock().expect("lock").contains(&on.load(Ordering::SeqCst))))
        };
        let stream = Mutex::new(stream);
        let polled = Mutex::new(Vec::new());
        let guest = Guest::default();
        let shell = Polling { guest: &guest, stream: &stream, device: &device, told, restarted: Cell::new(false), polled: &polled };
        *device.label.lock().expect("lock") = "after".into();
        // What `ui_stop_for_restart` does to the server that runs: marks it as leaving with the
        // framework, then stops it (its connection closes).
        let invalidate = || {
            marked.lock().expect("lock").push(on.load(Ordering::SeqCst));
            device.send(Step::Fail("extract: the UI server closed the connection (is it running? `ui_start` starts it)".into()));
        };
        let req = parse(&json!({"setting": "language", "value": "ja-JP"})).expect("req");
        assert!(apply_invalidating(&shell, Some(34), &req, Requested::Auto, &Fake::default(), &invalidate).is_ok());
        let mut stream = stream.into_inner().expect("lock");
        let polled = polled.into_inner().expect("lock");
        let resets = polled.iter().filter(|p| matches!(p, Ok(Some(Change::Reset)))).count();
        assert_eq!((resets, polled.iter().filter(|p| p.is_err()).count()), (1, 0), "told: {told}: {polled:?}");
        assert_eq!((device.opened(), on.load(Ordering::SeqCst)), (2, 2), "told: {told}: watched the replacement once");
        assert_eq!(*marked.lock().expect("lock"), [1], "told: {told}: only the old server was stopped");
        assert_eq!(label(&stream).as_deref(), Some("after"));
        device.send(Step::Diff(json!({"seq": 5})));
        assert_eq!(stream.next(Duration::from_secs(1)), Ok(Some(Change::Diff(json!({"seq": 5})))), "told: {told}: and it keeps delivering");
    }
}
