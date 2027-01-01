//! The Android source (#6295): what counts as a jump and what as a ramp, and both paths against a
//! console and an `adb` the tests script. `live` compares the two on a real emulator.

#![allow(clippy::unwrap_used)]

use sim_recording::recording::device_state::Row;

use super::*;

const MS: u64 = 1_000_000;

fn at(angle: f64) -> State {
    State { angle: Some(angle), ..State::default() }
}

/// What [`Motion`] gives out for angles read at times in ms: time, angle, moving.
fn given(readings: &[(u64, f64)]) -> Vec<(u64, f64, bool)> {
    let (mut motion, mut out) = (Motion::default(), Vec::new());
    for (t, angle) in readings {
        motion.read(t * MS, at(*angle), |t, s| out.push((t / MS, s.angle.unwrap(), s.moving)));
    }
    out
}

/// The rows a recording writes of those.
fn rows(readings: &[(u64, f64)]) -> Vec<(u64, f64, bool)> {
    let into = Readings::new(0);
    for (t, angle, moving) in given(readings) {
        into.push(t * MS, State { moving, ..at(angle) });
    }
    into.close(i64::MAX).iter().map(|r| (r.t as u64 / MS, r.state.angle.unwrap(), r.state.moving)).collect()
}

#[test]
fn a_hinge_at_rest_says_nothing_twice() {
    assert_eq!(given(&[(0, 180.0), (250, 180.0), (500, 180.0), (9000, 180.0)]), [(0, 180.0, false)]);
}

#[test]
fn one_step_is_a_jump_at_its_time_and_not_a_line_from_the_reading_before() {
    let jump = [(0, 180.0), (250, 180.0), (500, 0.0), (600, 0.0), (900, 0.0), (1000, 0.0), (1250, 0.0)];
    assert_eq!(rows(&jump), [(0, 180.0, false), (500, 0.0, false)]);
    // Not yet clear at 900 ms.
    assert_eq!(given(&jump[..5]), [(0, 180.0, false)]);
}

#[test]
fn a_ramp_starts_at_the_reading_before_it_and_rests_at_its_first_still_one() {
    let ramp = [(0, 0.0), (250, 0.0), (500, 10.0), (600, 20.0), (700, 30.0), (800, 30.0), (900, 30.0), (1200, 30.0), (1450, 30.0)];
    let want = [(0, 0.0, false), (250, 0.0, true), (500, 10.0, true), (600, 20.0, true), (700, 30.0, true), (800, 30.0, false)];
    assert_eq!(rows(&ramp), want);
}

#[test]
fn a_ramp_that_stalls_goes_on_as_one_movement() {
    let ramp = [(0, 0.0), (100, 10.0), (200, 20.0), (300, 20.0), (400, 20.0), (500, 30.0), (600, 30.0), (1000, 30.0)];
    let rows = rows(&ramp);
    assert!(rows[..rows.len() - 1].iter().skip(1).all(|r| r.2), "{rows:?}");
    // The line to 30 degrees starts where the stall ended.
    assert!(rows.contains(&(400, 20.0, true)) && rows.ends_with(&[(500, 30.0, true), (600, 30.0, false)]), "{rows:?}");
}

#[test]
fn what_the_guest_says_has_its_own_time_only_while_the_hinge_rests() {
    let (mut motion, mut out) = (Motion::default(), Vec::new());
    let off = Guest { screen: Some(Screen::Off), rotation: Some(90) };
    motion.read(100, at(0.0), |t, s| out.push((t, s)));
    motion.read(500, at(0.0), |t, s| out.push((t, s)));
    motion.guest(300, off, false, |t, s| out.push((t, s)));
    assert_eq!(out.last(), Some(&(300, State { screen: Some(Screen::Off), ..at(0.0) })), "before the last reading, after the last given");
    motion.guest(50, off, true, |t, s| out.push((t, s)));
    assert_eq!(out.last().map(|(t, s)| (*t, s.rotation)), Some((300, Some(90))), "never before what was given");
    // Moving: at the last reading.
    let n = out.len();
    motion.read(600 * MS, at(10.0), |t, s| out.push((t, s)));
    motion.read(700 * MS, at(20.0), |t, s| out.push((t, s)));
    motion.guest(650 * MS, Guest::default(), false, |t, s| out.push((t, s)));
    motion.rest(|t, s| out.push((t, s)));
    assert_eq!(out[n..].iter().map(|(t, _)| *t).collect::<Vec<_>>(), [500, 600 * MS, 700 * MS, 700 * MS]);
}

#[test]
fn the_consoles_hinge_angle_is_read_as_emu_and_stock_print_it() {
    let angle = |l: &str| sensor_angle(&[l.to_owned()]);
    assert_eq!(angle("hinge-angle0 = 90"), Some(90.0));
    assert_eq!(angle("hinge-angle0 = 12.5:0:0"), Some(12.5));
    assert_eq!((angle("hinge-angle1 = 90"), angle("hinge-angle0 = nan"), sensor_angle(&[])), (None, None, None));
}

#[test]
fn a_screen_the_guest_does_not_tell_of_is_absent() {
    let guest = |screen_on, locked| Guest::from(Foreground { screen_on, locked, ..Foreground::default() }).screen;
    assert_eq!(guest(Some(true), Some(false)), Some(Screen::On));
    assert_eq!(guest(Some(true), None), None, "it may be locked");
    assert_eq!(guest(Some(true), Some(true)), Some(Screen::Locked));
    assert_eq!(guest(Some(false), Some(true)), Some(Screen::Off));
    assert_eq!(guest(None, Some(true)), None);
}

/// How the device is held, without how that is known.
fn held(r: &Row) -> State {
    State { moving: false, src: Src::default(), ..r.state.clone() }
}

/// The rows of a recording that ended without a gap or a late reading.
fn ended(into: &Readings) -> Vec<Row> {
    let rows = into.close(i64::MAX);
    assert!(rows.iter().all(|r| !r.state.unknown), "{rows:?}");
    assert_eq!(into.warnings(false, i64::MIN, i64::MAX), [""; 0]);
    rows
}

/// An open device, its screen on.
#[cfg(unix)]
fn open() -> State {
    let (display, posture) = (Some(Display::Inner), Some(Posture::Open));
    State { display, posture, rotation: Some(0), screen: Some(Screen::On), ..at(180.0) }
}

#[cfg(unix)]
mod scripted {
    use std::io::Write;
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::path::PathBuf;

    use sim_core::device::DeviceState;
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::Platform;

    use super::*;

    const IMAGE: &str = "system-images;android-36;google_apis;x86_64";

    #[derive(Default)]
    struct Hinged {
        angle: f32,
        folded: bool,
        waiting: bool,
        /// An emulator without simee's own commands.
        stock: bool,
        /// Emu doesn't know which way the guest is turned (API 30).
        unturned: bool,
        /// Takes commands and answers none.
        wedged: bool,
        sessions: Vec<TcpStream>,
        asked: usize,
    }

    /// An SDK, an AVD home, a console of an advertised emulator, and an `adb` that answers from files.
    struct Rig {
        android: Android,
        console: Arc<Mutex<Hinged>>,
        root: sim_core::scratch::Scratch,
    }

    impl Rig {
        fn new(kind: FormFactor) -> Rig {
            sim_android::adb::Mode::pin(sim_android::adb::Mode::Binary);
            let root = sim_core::scratch::Scratch::short("sr-fold");
            let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
            let tools = root.join("sdk/platform-tools");
            for dir in [&image, &tools, &root.join("running")] {
                std::fs::create_dir_all(dir).unwrap();
            }
            std::fs::write(image.join("system.img"), b"s").unwrap();
            std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").unwrap();
            let mut android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
            android.running_dir = Some(root.join("running"));
            android.create("pixel", IMAGE, Some(kind)).unwrap();
            let script = r#"cd "${0%/*}"
case "$*" in
  *"exec-out trap"*"logcat -b events"*) echo "$*" >> logs; echo $$ > log.pid; exec tail -n +1 -f events;;
  *"emu sensor get hinge-angle0"*) cat angle; echo OK;;
  *dumpsys*) if [ -e broken ]; then echo x >> dumps; exit 1; fi; echo x >> dumps; [ -e hung ] && exec sleep 3; cat front;;
  *) exit 1;;
esac
"#;
            sim_android::testing::write_script(&tools.join("adb"), script);
            let rig = Rig { android, console: Arc::default(), root };
            rig.file("events", "");
            rig.file("angle", "hinge-angle0 = 180:0:0\n");
            rig.guest("Awake", false, 0);
            rig.serve();
            rig
        }

        fn tool(&self, name: &str) -> PathBuf {
            self.root.join("sdk/platform-tools").join(name)
        }

        fn file(&self, name: &str, text: &str) {
            std::fs::write(self.tool(name), text).unwrap();
        }

        /// How the guest's `dumpsys` says it is.
        fn guest(&self, wakefulness: &str, keyguard: bool, quarter: u32) {
            self.file(
                "front",
                &format!(
                    "@@simee-foreground:policy\n  KeyguardServiceDelegate\n    showing={keyguard}\n    occluded=false\n\
                     @@simee-foreground:power\n  mWakefulness={wakefulness}\n@@simee-foreground:displays\n  Display: mDisplayId=0\n\
                     \x20   DisplayRotation\n      mRotation={quarter} \n@@simee-foreground:end\n"
                ),
            );
        }

        /// The guest logs an event, which a `logcat` that asked for its tag prints.
        fn log(&self, tag: &str) {
            wait_until("the guest's log", || rig_asks(&self.tool("logs"), tag));
            let mut events = std::fs::OpenOptions::new().append(true).open(self.tool("events")).unwrap();
            events.write_all(format!("I/{tag}(  600): 0\n").as_bytes()).unwrap();
        }

        fn count(&self, file: &str) -> usize {
            std::fs::read_to_string(self.tool(file)).unwrap_or_default().lines().count()
        }

        fn ad(&self) -> PathBuf {
            self.root.join("running").join(format!("pid_{}.ini", std::process::id()))
        }

        /// Starts an emulator: its console, and what says where that is.
        fn serve(&self) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let console = self.console.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    console.lock().unwrap().sessions.push(stream.try_clone().unwrap());
                    let console = console.clone();
                    std::thread::spawn(move || session(stream, &console));
                }
            });
            let ad = format!("port.serial={port}\nport.adb={}\navd.name=pixel\nemulator=simee\n", port.wrapping_add(1));
            std::fs::write(self.ad(), ad).unwrap();
        }

        /// The guest's log ends, as it does with the emulator.
        fn end_log(&self) {
            let pid = std::fs::read_to_string(self.tool("log.pid")).unwrap();
            assert!(std::process::Command::new("kill").arg(pid.trim()).status().unwrap().success());
        }

        /// The emulator goes away.
        fn quit(&self) {
            std::fs::remove_file(self.ad()).unwrap();
            for s in self.console.lock().unwrap().sessions.drain(..) {
                let _ = s.shutdown(Shutdown::Both);
            }
        }

        fn fold(&self, angle: f32, folded: bool, waiting: bool) {
            let mut c = self.console.lock().unwrap();
            (c.angle, c.folded, c.waiting) = (angle, folded, waiting);
        }

        fn start(&self, path: Path) -> Option<(Readings, Source)> {
            let (udid, name) = ("pixel".to_owned(), "pixel".to_owned());
            let target = Target {
                platform: Platform::Android,
                udid,
                name,
                state: DeviceState::Booted,
                avd_dir: None,
                screen: None,
                set: None,
                external: false,
            };
            let into = Readings::new(sim_hostclock::mono_ns());
            source_on(self.android.clone(), &target, into.clone(), path).unwrap().map(|s| (into, s))
        }
    }

    /// Whether the last `logcat` started asked for `tag`.
    fn rig_asks(logs: &std::path::Path, tag: &str) -> bool {
        std::fs::read_to_string(logs).is_ok_and(|l| l.lines().last().is_some_and(|l| l.split_whitespace().any(|w| w == tag)))
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.ad());
        }
    }

    fn session(stream: TcpStream, console: &Mutex<Hinged>) {
        let mut out = stream.try_clone().unwrap();
        let _ = out.write_all(b"Android Console: type 'help' for a list of commands\r\nOK\r\n");
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            let mut c = console.lock().unwrap();
            c.asked += 1;
            if c.wedged {
                continue;
            }
            let (posture, visible, size) = if c.folded { (1, "949x1840+629+0", "1080x2092") } else { (3, "2208x1840+0+0", "2208x1840") };
            let reply = match line.trim() {
                l if l.starts_with("auth") => "OK".to_owned(),
                "fold status" if !c.stock => format!(
                    "angle: {}\r\nposture: x ({posture})\r\nfolded: {}\r\nvisible: {visible}\r\nsize: {size}\r\npostures: 1,2,3\r\nview: {}\r\nOK",
                    c.angle,
                    c.folded,
                    if c.waiting { "waiting" } else { "shown" }
                ),
                "rotation" if c.unturned => "rotation: unknown\r\nOK".to_owned(),
                "rotation" if !c.stock => "rotation: 0\r\nOK".to_owned(),
                _ => "KO: unknown command".to_owned(),
            };
            if out.write_all(format!("{reply}\r\n").as_bytes()).is_err() {
                return;
            }
        }
    }

    fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The rows read so far.
    fn so_far(into: &Readings) -> Vec<Row> {
        crate::device_state::lock(&into.staged).rows.clone().finish(i64::MAX)
    }

    fn wait_for(into: &Readings, what: &str, cond: impl Fn(&Row) -> bool) {
        wait_until(what, || so_far(into).last().is_some_and(&cond));
    }

    #[test]
    fn a_foldables_screens_are_its_avds_panel_and_the_region_it_shows_folded() {
        let screens = |rig: &Rig| -> Vec<_> {
            let (udid, name) = ("pixel".to_owned(), "pixel".to_owned());
            let state = DeviceState::Booted;
            let target = Target { platform: Platform::Android, udid, name, state, avd_dir: None, screen: None, set: None, external: false };
            displays_on(&rig.android, &target).into_iter().map(|d| (d.name, d.width, d.height)).collect()
        };
        let rig = Rig::new(FormFactor::Foldable);
        assert_eq!(screens(&rig), [("outer".to_owned(), 1080, 2092), ("inner".to_owned(), 2208, 1840)]);
        // The console's `visible` while folded, which is what a recording's pictures show.
        assert!(sim_recording::playback::same_shape((949, 1840), (1080, 2092)));
        let (into, source) = rig.start(Path::Auto).unwrap();
        (source.stop)();
        assert_eq!(into.said_displays().len(), 2, "said as the source starts");
        assert_eq!(screens(&Rig::new(FormFactor::Phone)), []);
    }

    #[test]
    fn a_phone_has_no_source_and_is_asked_nothing() {
        let rig = Rig::new(FormFactor::Phone);
        assert!(rig.start(Path::Auto).is_none());
        assert_eq!((rig.console.lock().unwrap().sessions.len(), rig.count("dumps"), rig.count("logs")), (0, 0, 0));
    }

    #[test]
    fn the_native_path_reads_the_console_and_the_guest_only_after_it_logs_a_change() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        let (into, source) = rig.start(Path::Auto).unwrap();
        assert_eq!(source.name, "console");
        wait_for(&into, "the open device", |r| held(r) == open());
        // The hinge is shut and the guest hasn't drawn on the outer screen yet.
        rig.fold(0.0, true, true);
        wait_for(&into, "the shut hinge", |r| r.state.angle == Some(0.0) && r.state.posture == Some(Posture::Closed));
        assert_eq!(so_far(&into).last().unwrap().state.display, Some(Display::Inner));
        rig.fold(0.0, true, false);
        wait_for(&into, "the outer screen", |r| r.state.display == Some(Display::Outer));
        wait_until("the guest's log", || rig.count("logs") == 1);
        // What a guest logs when it folds; emu says the rotation.
        rig.log("configuration_changed");
        std::thread::sleep(CONFIRM);
        assert_eq!(rig.count("dumps"), 1, "folding asks the guest nothing");
        rig.guest("Asleep", true, 0);
        rig.log("screen_toggled");
        wait_for(&into, "the screen off", |r| r.state.screen == Some(Screen::Off));
        rig.guest("Awake", true, 0);
        rig.log("screen_toggled");
        wait_for(&into, "the lock screen", |r| r.state.screen == Some(Screen::Locked));
        (source.stop)();
        let rows = ended(&into);
        assert!(rows.iter().all(|r| !r.state.moving), "each step was a jump: {rows:?}");
        assert_eq!(rows.last().unwrap().state.screen, Some(Screen::Locked), "the stop says nothing of the screen");
    }

    #[test]
    fn an_emulator_without_fold_status_is_read_through_adb() {
        for path in [Path::Auto, Path::Stock] {
            let rig = Rig::new(FormFactor::Foldable);
            rig.console.lock().unwrap().stock = path == Path::Auto;
            let (into, source) = rig.start(path).unwrap();
            wait_for(&into, "the open device", |r| held(r) == open());
            rig.file("angle", "hinge-angle0 = 0:0:0\n");
            rig.guest("Awake", false, 1);
            rig.log("configuration_changed");
            wait_for(&into, "the shut, turned device", |r| {
                (r.state.angle, r.state.display, r.state.posture) == (Some(0.0), Some(Display::Outer), Some(Posture::Closed))
                    && r.state.rotation.is_some_and(|r| r != 0)
            });
            (source.stop)();
            ended(&into);
        }
    }

    #[test]
    fn a_device_that_goes_away_is_a_gap_and_one_that_is_back_is_read_again() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "a reading", |r| r.state.angle == Some(180.0));
        rig.quit();
        wait_for(&into, "the gap", |r| r.state.unknown);
        rig.fold(0.0, true, false);
        rig.serve();
        wait_for(&into, "the device back", |r| r.state.angle == Some(0.0) && !r.state.moving);
        (source.stop)();
    }

    #[test]
    fn a_console_that_answers_nothing_holds_no_stop_up_and_is_a_gap() {
        let rig = Rig::new(FormFactor::Foldable);
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "a reading", |_| true);
        let asked = {
            let mut c = rig.console.lock().unwrap();
            c.wedged = true;
            c.asked
        };
        // Past the next question, which is the last until it is answered.
        std::thread::sleep(Duration::from_millis(1000));
        assert_eq!(rig.console.lock().unwrap().asked, asked + 1);
        let began = Instant::now();
        (source.stop)();
        assert!(began.elapsed() < STOP_WAIT + Duration::from_secs(2), "{:?}", began.elapsed());
        assert!(STOP_WAIT < crate::logs::STOP_WAIT, "the recording waits longer than the source");
        assert!(into.close(i64::MAX).last().unwrap().state.unknown);
        rig.quit();
    }

    #[test]
    fn a_guest_that_does_not_answer_keeps_its_last_state_and_is_asked_again() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "the open device", |r| held(r) == open());
        rig.guest("Asleep", true, 0);
        rig.file("broken", "");
        let dumps = rig.count("dumps");
        rig.log("screen_toggled");
        // One for the event and one to confirm it; both fail.
        wait_until("two failed dumpsys", || rig.count("dumps") >= dumps + 2);
        wait_until("the warning", || !into.warnings(false, i64::MIN, i64::MAX).is_empty());
        assert!(into.warnings(false, i64::MIN, i64::MAX)[0].starts_with("stale:device_state"));
        assert_eq!(so_far(&into).last().unwrap().state.screen, Some(Screen::On));
        // The guest logs nothing more.
        std::fs::remove_file(rig.tool("broken")).unwrap();
        wait_for(&into, "the screen off", |r| r.state.screen == Some(Screen::Off));
        (source.stop)();
        assert!(into.close(i64::MAX).iter().all(|r| r.state.screen.is_some()), "no row lost the screen");
    }

    #[test]
    fn a_new_emulator_is_not_said_to_be_as_the_last_one_was() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        rig.console.lock().unwrap().unturned = true;
        rig.guest("Asleep", true, 0);
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "the screen off", |r| r.state.screen == Some(Screen::Off));
        rig.quit();
        rig.end_log();
        wait_for(&into, "the gap", |r| r.state.unknown);
        // The new guest says how it is turned, and nothing yet of its screen.
        rig.file(
            "front",
            "@@simee-foreground:policy\n@@simee-foreground:power\n@@simee-foreground:displays\n  Display: mDisplayId=0\n\
             \x20   DisplayRotation\n      mRotation=1 \n@@simee-foreground:end\n",
        );
        rig.serve();
        wait_for(&into, "the turned device", |r| r.state.rotation.is_some_and(|r| r != 0));
        assert_eq!(so_far(&into).last().unwrap().state.screen, None);
        rig.guest("Awake", false, 1);
        wait_for(&into, "the screen on", |r| r.state.screen == Some(Screen::On));
        (source.stop)();
    }

    /// The stop then pushes a second gap, at a time that was asked before: it must change nothing.
    #[test]
    fn a_stop_while_a_gone_device_is_reached_for_again_warns_of_nothing_late() {
        for began in [true, false] {
            let rig = Rig::new(FormFactor::Foldable);
            if !began {
                rig.quit();
            }
            let (into, source) = rig.start(Path::Auto).unwrap();
            if began {
                wait_for(&into, "a reading", |r| r.state.angle.is_some());
                rig.quit();
            }
            wait_for(&into, "the gap", |r| r.state.unknown);
            // A tick has written it.
            let written = crate::device_state::lock(&into.staged).rows.settled(i64::MAX);
            rig.console.lock().unwrap().wedged = true;
            rig.serve();
            wait_until("the reader", || !rig.console.lock().unwrap().sessions.is_empty());
            (source.stop)();
            let rest = into.close(i64::MAX);
            assert!(written.last().unwrap().state.unknown && rest.is_empty(), "began {began}: {rest:?}");
            let warned = into.warnings(true, 0, i64::MAX);
            assert!(!warned.iter().any(|w| w.starts_with("late")), "began {began}: {warned:?}");
            rig.quit();
        }
    }

    #[test]
    fn a_rotation_emu_does_not_know_is_the_guests() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        rig.console.lock().unwrap().unturned = true;
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "the open device", |r| held(r) == open());
        rig.guest("Awake", false, 1);
        rig.log("configuration_changed");
        wait_for(&into, "the turned device", |r| r.state.rotation.is_some_and(|r| r != 0));
        (source.stop)();
        ended(&into);
    }

    #[test]
    fn an_activity_over_the_lock_screen_is_a_screen_that_is_on() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        rig.guest("Awake", true, 0);
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "the lock screen", |r| r.state.screen == Some(Screen::Locked));
        rig.guest("Awake", false, 0);
        rig.log("wm_set_resumed_activity");
        wait_for(&into, "the camera", |r| r.state.screen == Some(Screen::On));
        // Unlocked, an activity that comes to the front is no reason to ask.
        std::thread::sleep(CONFIRM * 3);
        let dumps = rig.count("dumps");
        rig.log("wm_set_resumed_activity");
        std::thread::sleep(CONFIRM);
        assert_eq!(rig.count("dumps"), dumps);
        (source.stop)();
        ended(&into);
    }

    #[test]
    fn a_recording_that_ends_right_after_a_fold_has_it() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_for(&into, "the open device", |r| held(r) == open());
        rig.fold(0.0, true, false);
        wait_until("the fold read", || !crate::device_state::lock(&into.staged).pending.is_empty());
        assert_eq!(so_far(&into).last().unwrap().state.angle, Some(180.0), "not clear yet");
        assert_eq!(into.close(i64::MAX).last().unwrap().state.angle, Some(0.0));
        (source.stop)();
    }

    #[test]
    fn a_take_stopped_before_the_guest_answered_has_the_hinge_and_a_warning() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.fold(180.0, false, false);
        rig.file("hung", "");
        let (into, source) = rig.start(Path::Auto).unwrap();
        wait_until("dumpsys", || rig.count("dumps") == 1);
        (source.stop)();
        let rows = into.close(i64::MAX);
        assert_eq!(rows.iter().map(|r| (r.state.angle, r.state.screen)).collect::<Vec<_>>(), [(Some(180.0), None)]);
        assert!(into.warnings(false, i64::MIN, i64::MAX)[0].starts_with("stale:device_state"));
    }

    #[test]
    fn a_take_stopped_before_anything_was_read_is_a_gap() {
        let rig = Rig::new(FormFactor::Foldable);
        rig.console.lock().unwrap().wedged = true;
        let (into, source) = rig.start(Path::Auto).unwrap();
        (source.stop)();
        assert!(into.close(i64::MAX).last().unwrap().state.unknown);
        rig.quit();
    }
}

/// Both paths at once on the running foldable AVD `SIMEE_E2E_AVD`, for `SIMEE_E2E_SECONDS` (30), while
/// someone folds, turns and locks it. Prints both tracks; they must end the same.
#[test]
#[ignore = "needs a running foldable AVD in SIMEE_E2E_AVD"]
fn live() {
    let avd = std::env::var("SIMEE_E2E_AVD").unwrap();
    let seconds = std::env::var("SIMEE_E2E_SECONDS").map_or(30, |s| s.parse().unwrap());
    let (udid, platform) = (avd.clone(), sim_core::platform::Platform::Android);
    let state = sim_core::device::DeviceState::Booted;
    let target = Target { platform, udid, name: avd, state, avd_dir: None, screen: None, set: None, external: false };
    let origin = sim_hostclock::mono_ns();
    let started = [Path::Auto, Path::Stock].map(|path| {
        let into = Readings::new(origin);
        (path, into.clone(), source_on(Android::from_env(), &target, into, path).unwrap().unwrap())
    });
    std::thread::sleep(Duration::from_secs(seconds));
    let tracks = started.map(|(path, into, source)| {
        let began = Instant::now();
        (source.stop)();
        let took = began.elapsed();
        println!("{path:?}: stopped in {took:?}");
        let rows = ended(&into);
        for r in &rows {
            println!("{path:?} {}", serde_json::to_string(r).unwrap());
        }
        assert!(took < STOP_WAIT, "{took:?}");
        rows
    });
    assert_eq!(held(tracks[0].last().unwrap()), held(tracks[1].last().unwrap()));
}
