//! An Android guest's rotations as `device` events (#1344): the turn's line, and a take on a
//! device whose display socket is a fake emulator that sends `EMUO` records.

#![allow(clippy::unwrap_used)]

use sim_core::rotation::Rotation;

use super::rotation::turn;

#[test]
fn a_turn_is_a_guest_rotate_event_in_degrees_and_no_turn_is_none() {
    assert!(turn(Rotation::Deg90, Rotation::Deg90, 5).is_none());
    let note = turn(Rotation::Deg0, Rotation::Deg270, 5).unwrap();
    assert_eq!((note.track, note.kind, note.src, note.t_ns, note.d_ns, note.ok), ("device", "rotate", "guest", 5, 0, None));
    assert_eq!(note.args, serde_json::json!({"rotation": 270, "from": 0}));
}

#[cfg(unix)]
mod on_a_display {
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, channel};
    use std::thread::JoinHandle;

    use sim_core::device::DeviceState;
    use sim_core::net::UnixListener;
    use sim_core::rotation::Rotation;
    use sim_core::stream::{FrameHeader, Record};

    use super::super::tests::CountingMedia;
    use super::super::*;
    use crate::stream::Target;

    /// A fake emulator's display socket: it sends where the guest is, then each turn it is told
    /// to, ahead of a frame, as emu does to a client that sent `rotates`. Joining it says the
    /// lines it got and whether the client closed the connection.
    struct Emulator {
        avd: PathBuf,
        turns: std::sync::mpsc::Sender<Rotation>,
        server: Option<JoinHandle<(Vec<String>, bool)>>,
    }

    impl Emulator {
        fn new(at: Rotation) -> Emulator {
            static N: AtomicU64 = AtomicU64::new(0);
            // Under /tmp: a socket path must fit a unix socket address (104 bytes on macOS).
            let avd = PathBuf::from("/tmp").join(format!("sr-rot-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(avd.join("simee")).unwrap();
            let listener = UnixListener::bind(sim_android::display::socket(&avd)).unwrap();
            let (turns, told): (_, Receiver<Rotation>) = channel();
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(conn.try_clone().unwrap()).lines();
                let got: Vec<String> = (0..3).map(|_| lines.next().unwrap().unwrap()).collect();
                let send = |conn: &mut sim_core::net::UnixStream, r: Rotation, n: u64| {
                    let h = FrameHeader { width: 1, height: 2, device_width: 16, device_height: 32, frame: n, len: 8 };
                    let msg = [Record::Rotation(r).encode().to_vec(), h.encode().to_vec(), vec![0; 8]].concat();
                    conn.write_all(&msg).unwrap();
                };
                send(&mut conn, at, 1);
                for (n, r) in told.iter().enumerate() {
                    send(&mut conn, r, n as u64 + 2);
                }
                // The watch closes the connection when the device isn't recorded any more.
                (got, lines.next().is_none())
            });
            Emulator { avd, turns, server: Some(server) }
        }

        fn devices(&self) -> impl FnMut(&Value, bool) -> Result<Target, String> + use<> {
            let avd = self.avd.clone();
            move |_, _| {
                Ok(Target {
                    platform: Platform::Android,
                    udid: "pixel".into(),
                    name: "pixel".into(),
                    state: DeviceState::Booted,
                    avd_dir: Some(avd.clone()),
                    screen: Some((96, 160)),
                    set: None,
                })
            }
        }

        /// Stops sending turns and waits for the client to close.
        fn join(mut self) -> (Vec<String>, bool) {
            let (tx, _) = channel();
            drop(std::mem::replace(&mut self.turns, tx));
            self.server.take().unwrap().join().unwrap()
        }
    }

    impl Drop for Emulator {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.avd);
        }
    }

    fn recorders(root: &std::path::Path) -> Arc<Recorders> {
        let none = |_: &Value, _: bool| -> Result<Target, String> { Err("no lookup".into()) };
        Recorders::new(
            root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(none),
        )
    }

    fn events(rec: &Recorders, id: &str) -> Vec<Value> {
        let dir = rec.store.dir("pixel", id).unwrap();
        let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_take_records_each_guest_turn_after_the_baseline_and_lets_the_display_go_at_its_stop() {
        let root = std::env::temp_dir().join(format!("simee-record-rot-{}", std::process::id()));
        let rec = recorders(&root);
        let emu = Emulator::new(Rotation::Deg90);
        let mut devices = emu.devices();
        let id = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap()["id"].as_str().unwrap().to_owned();
        assert!(rec.watches_rotations("pixel"));
        emu.turns.send(Rotation::Deg180).unwrap();
        emu.turns.send(Rotation::Deg0).unwrap();
        wait_until("two turns", || events(&rec, &id).len() >= 2);
        rec.call("record_stop", &json!({"id": id}), &mut devices).unwrap();
        assert!(!rec.watches_rotations("pixel"), "nothing records it: the watch went");
        let (lines, closed) = emu.join();
        assert_eq!(lines, ["rotates", "fps 10", "hello 16"]);
        assert!(closed, "the display connection closed with the watch");
        let rows = events(&rec, &id);
        let seen: Vec<(&str, &str, &str, &Value)> = rows
            .iter()
            .map(|r| (r["track"].as_str().unwrap(), r["type"].as_str().unwrap(), r["src"].as_str().unwrap(), &r["args"]))
            .collect();
        let (a, b) = (json!({"rotation": 180, "from": 90}), json!({"rotation": 0, "from": 180}));
        assert_eq!(seen, [("device", "rotate", "guest", &a), ("device", "rotate", "guest", &b)], "the baseline isn't an event");
        assert!(rows.iter().all(|r| r.get("d").is_none() && r.get("ok").is_none()), "{rows:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_device_without_a_display_still_records_and_an_ios_device_is_never_watched() {
        let root = std::env::temp_dir().join(format!("simee-record-rot-none-{}", std::process::id()));
        let rec = recorders(&root);
        let gone = PathBuf::from("/nonexistent-avd");
        let mut devices = |p: &Value, _: bool| -> Result<Target, String> {
            let ios = p["device"] == "iphone";
            Ok(Target {
                platform: if ios { Platform::Ios } else { Platform::Android },
                udid: p["device"].as_str().unwrap().into(),
                name: "x".into(),
                state: DeviceState::Booted,
                avd_dir: (!ios).then(|| gone.clone()),
                screen: Some((96, 160)),
                set: None,
            })
        };
        let started = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap();
        assert!(!rec.watches_rotations("pixel"), "no display socket: no watch, the take goes on");
        rec.call("record_stop", &json!({"id": started["id"]}), &mut devices).unwrap();
        if cfg!(target_os = "macos") {
            let started = rec.call("record_start", &json!({"device": "iphone"}), &mut devices).unwrap();
            assert!(!rec.watches_rotations("iphone"));
            rec.call("record_stop", &json!({"id": started["id"]}), &mut devices).unwrap();
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
