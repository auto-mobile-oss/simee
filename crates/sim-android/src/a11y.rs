//! The accessibility tree of a running device, read with `uiautomator dump` over adb (#671).
//!
//! No agent is installed: UiAutomation runs as the shell user. The dump costs about 2 s per call
//! on a 4-vCPU guest (the time is the JVM starting, not the tree), and has no heading flag, state
//! description or accessibility focus; `docs/research/a11y-tree.md` has the numbers and the
//! decision. The parsing is `sim_a11y::uiautomator`.

use std::path::Path;
use std::time::{Duration, Instant};

use sim_a11y::uiautomator_wire::{self, Printed};
use sim_a11y::{A11yNode, Layer, uiautomator, window_insets};

use crate::apps::Adb;

/// `--compressed` leaves out the views accessibility ignores. `/dev/tty` under `exec-out` (no pty)
/// is the command's stdout, so no file is written on the device.
const DUMP: &str = "uiautomator dump --compressed /dev/tty";
/// How long one dump gets; a loaded guest takes several seconds.
const DUMP_LIMIT: Duration = Duration::from_secs(30);
/// What a stock read's other commands (`wm`, `dumpsys`) get beside its dump.
const AROUND_DUMP: Duration = Duration::from_secs(10);
/// How often a dump that failed the way an animating screen makes it fail is tried again.
const ATTEMPTS: usize = 3;
/// What uiautomator prints when the window is changing under it.
const TRANSIENT: [&str; 2] = ["null root node", "could not get idle state"];

impl Adb {
    /// The screen's accessibility tree. An animating screen can make uiautomator fail; that is
    /// tried again up to three times before it is reported.
    ///
    /// A dump the system killed, or one that printed nothing, is what another UiAutomation client
    /// holding the connection looks like (#2114): the device is then asked who holds it (simee's
    /// own UI server, a `uiautomator` or an instrumentation), and the error names it.
    pub fn a11y_tree(&self) -> Result<A11yNode, String> {
        let mut last = String::new();
        for _ in 0..ATTEMPTS {
            let (_, text) = self.run(&["exec-out", DUMP], DUMP_LIMIT)?;
            match uiautomator::parse(&text) {
                Ok(tree) => return Ok(tree),
                Err(why) => {
                    if (killed(&text) || text.trim().is_empty())
                        && let Some(holder) = self.uiautomation_holder()
                    {
                        return Err(format!("uiautomator couldn't dump the screen: {holder}"));
                    }
                    let transient = TRANSIENT.iter().any(|t| text.contains(t));
                    last = if text.trim().is_empty() { why } else { format!("{why}: {}", first_line(&text)) };
                    if !transient {
                        break;
                    }
                }
            }
        }
        Err(format!("uiautomator couldn't dump the screen ({last})"))
    }
}

/// What read a [`Adb::screen_tree`]: simee's UI server or a dump.
pub const SOURCE_SERVER: &str = "uiautomation";
pub const SOURCE_DUMP: &str = "uiautomator";

impl Adb {
    /// The screen's accessibility tree from whichever reader can have the device's one UiAutomation
    /// connection (#2114): simee's UI server when it runs (started by `observe` or `watch`, which
    /// hold the connection until `observe_stop`), read through it as one observe frame and turned
    /// into the dump's shape (`ObserveFrame::a11y_tree`); otherwise [`Adb::a11y_tree`]'s dump. The
    /// server isn't started here. With the source that read it: [`SOURCE_SERVER`] or [`SOURCE_DUMP`].
    ///
    /// A server of another simee build (another source version) is refused rather than read: an
    /// older one sends no `extras` flag, so the nodes AutoMobile keeps for their extras would go
    /// without a word, and a dump would be killed while it holds the connection.
    pub fn screen_tree(&self) -> Result<(A11yNode, &'static str), String> {
        self.screen_windows().map(|(tree, source, _)| (tree, source))
    }

    fn screen_windows(&self) -> Result<Screen, String> {
        shared_tree(&crate::ui::version(), || self.ui_running_server(), || self.ui_connect()?.observe(), || self.a11y_tree())
    }

    /// [`Adb::a11y_tree`]'s dump with what covers what. A dump lists no windows: its layers are its own
    /// trees and the keyboard over them, as the window manager says (API 30 and up); `None` when that
    /// can't be read.
    pub fn dump_layers(&self) -> Result<Screen, String> {
        let tree = self.a11y_tree()?;
        let layers = self.layers_over(&tree);
        Ok((tree, SOURCE_DUMP, layers))
    }

    fn layers_over(&self, tree: &A11yNode) -> Option<Vec<Layer>> {
        let (_, text) = self.run(&["exec-out", uiautomator_wire::window_read()], AROUND_DUMP).ok()?;
        dump_layers(tree, &text)
    }

    /// The screen's tree with the windows it is made of, through simee's UI server only: the one that runs, which is left
    /// running, or one started for this read and stopped after it, so that `uiautomator` and
    /// instrumentation can connect once this returns. A caller holds off the device's other readers
    /// meanwhile: one that connects to the server started here loses it.
    pub fn screen_once(&self, sdk_root: Option<&Path>) -> Result<Screen, String> {
        self.read_once(sdk_root).map_err(Unread::into_message)
    }

    /// [`Adb::screen_once`], or a dump when that server can't be started or read (an API level it
    /// doesn't run on, another client on the connection), with why. `layers` asks a dump for
    /// what covers what ([`Adb::dump_layers`]). A server of another simee build is refused, not dumped
    /// around: it holds the connection, so the dump would be killed.
    pub fn screen_auto(&self, sdk_root: Option<&Path>, layers: bool) -> Result<(Screen, Option<String>), String> {
        let dump = || if layers { self.dump_layers() } else { self.a11y_tree().map(|tree| (tree, SOURCE_DUMP, None)) };
        else_dump(self.read_once(sdk_root), dump)
    }

    fn read_once(&self, sdk_root: Option<&Path>) -> Result<Screen, Unread> {
        read_once(
            &crate::ui::version(),
            || self.ui_running_server(),
            || self.ui_start(sdk_root),
            || self.ui_connect()?.observe(),
            || self.ui_stop(),
        )
    }
}

/// A tree, what read it, and its windows when the reader lists them.
pub type Screen = (A11yNode, &'static str, Option<Vec<Layer>>);

/// The layers of a dump's `tree`, with `text` what [`uiautomator_wire::window_read`] printed.
fn dump_layers(tree: &A11yNode, text: &str) -> Option<Vec<Layer>> {
    let keyboard = window_insets::keyboard_now(&window_insets::Window::split(text), 0).ok()?;
    let own = tree.children.iter().enumerate();
    let own = own.filter_map(|(i, c)| Some(Layer { kind: "part".into(), bounds: c.bounds?, child: Some(i) }));
    Some(own.chain(keyboard.map(|bounds| Layer { kind: "keyboard".into(), bounds, child: None })).collect())
}

/// [`Adb::screen_tree`] over its three reads; `version` is this build's server version. A server
/// that runs but can't be read (it is going away) leaves the dump to say who holds the connection.
fn shared_tree(
    version: &str,
    running: impl FnOnce() -> Result<Option<(u32, String)>, String>,
    observe: impl FnOnce() -> Result<sim_a11y::wire::ObserveFrame, String>,
    dump: impl FnOnce() -> Result<A11yNode, String>,
) -> Result<Screen, String> {
    if let Ok(Some((api, running))) = running() {
        if running != version {
            return Err(another_build(&running, version));
        }
        if let Ok(frame) = observe() {
            return Ok(server_screen(&frame, api));
        }
    }
    dump().map(|tree| (tree, SOURCE_DUMP, None))
}

/// A server's `frame` as a [`Screen`]. AutoMobile's rules depend on the API level (wrapper pruning
/// from API 30); 0 is unknown.
fn server_screen(frame: &sim_a11y::wire::ObserveFrame, api: u32) -> Screen {
    let (tree, layers) = frame.a11y_layers(0, (api > 0).then_some(api));
    (tree, SOURCE_SERVER, Some(layers))
}

fn another_build(running: &str, version: &str) -> String {
    format!(
        "simee's UI server on the device is another simee build's (version {running}, this one's is {version}), \
         whose read lacks fields this tree needs: run `observe_stop`; the next `observe` starts this build's server"
    )
}

/// Why [`read_once`] has no tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Unread {
    /// A server of another simee build runs, and keeps the connection.
    AnotherBuild(String),
    /// The server couldn't be started or read.
    Failed(String),
}

impl Unread {
    fn into_message(self) -> String {
        match self {
            Unread::AnotherBuild(why) | Unread::Failed(why) => why,
        }
    }
}

/// [`Adb::screen_auto`] over its two reads.
fn else_dump(read: Result<Screen, Unread>, dump: impl FnOnce() -> Result<Screen, String>) -> Result<(Screen, Option<String>), String> {
    match read {
        Ok(screen) => Ok((screen, None)),
        Err(Unread::AnotherBuild(why)) => Err(why),
        Err(Unread::Failed(why)) => match dump() {
            Ok(screen) => Ok((screen, Some(format!("native failed: {why}")))),
            Err(stock) => Err(format!("native failed: {why}; then stock failed: {stock}")),
        },
    }
}

/// [`Adb::screen_once`] over its steps. Only a server `start` launched is stopped, whatever the read
/// answered. A stop that fails doesn't take the tree away: the server then stays, as after an
/// `observe`, and the next caller that needs the connection is told who holds it.
fn read_once(
    version: &str,
    running: impl FnOnce() -> Result<Option<(u32, String)>, String>,
    start: impl FnOnce() -> Result<crate::ui::UiServer, String>,
    observe: impl FnOnce() -> Result<sim_a11y::wire::ObserveFrame, String>,
    stop: impl FnOnce() -> Result<bool, String>,
) -> Result<Screen, Unread> {
    let (api, ours) = match running().map_err(Unread::Failed)? {
        Some((_, running)) if running != version => return Err(Unread::AnotherBuild(another_build(&running, version))),
        Some((api, _)) => (api, false),
        None => start().map(|server| (server.api, !server.reused)).map_err(Unread::Failed)?,
    };
    let frame = observe();
    if ours {
        let _ = stop();
    }
    frame.map(|frame| server_screen(&frame, api)).map_err(Unread::Failed)
}

/// What a dump prints when another UiAutomation client (simee's UI reader, a running uiautomator
/// or an instrumentation test) holds the connection: the system kills it.
const KILLED: &str = "Killed";

/// Whether a dump's output says the system killed it ([`KILLED`] on a line of its own).
fn killed(text: &str) -> bool {
    text.lines().any(|l| l.trim() == KILLED)
}

/// How long a stock action's `input` lines get (a long press holds for a second).
const INPUT_LIMIT: Duration = Duration::from_secs(20);

/// What each character of a run of `input` commands may add to that.
const INPUT_UNIT: Duration = Duration::from_millis(50);

impl Adb {
    /// Android's stock observe read (#2432): `uiautomator_wire::READ` in one `exec-out`, the
    /// uptime, the display's size and density and an uncompressed dump, with the round trip's
    /// time. An animating screen is tried again as [`Adb::a11y_tree`] does; a dump the system
    /// killed because another UiAutomation client holds the connection says so.
    pub fn stock_read(&self) -> Result<(Printed, Duration), String> {
        self.stock_read_within(None)
    }

    /// [`Adb::stock_read`] whose dumps get at most `limit` in all, however many tries that is (#4913):
    /// a moving screen otherwise takes three tries of about 11 s to fail.
    pub fn stock_read_within(&self, limit: Option<Duration>) -> Result<(Printed, Duration), String> {
        let mut last = String::new();
        let began = Instant::now();
        for attempt in 0..ATTEMPTS {
            let left = limit.map(|l| l.saturating_sub(began.elapsed()));
            if attempt > 0 && left.is_some_and(|l| l.is_zero()) {
                break;
            }
            let start = Instant::now();
            let bounded = left.map(uiautomator_wire::read_within);
            let read = bounded.as_deref().unwrap_or(uiautomator_wire::READ);
            let (_, text) = self.run(&["exec-out", read], DUMP_LIMIT.max(left.unwrap_or_default() + AROUND_DUMP))?;
            let took = start.elapsed();
            let printed = uiautomator_wire::split_read(&text);
            if printed.xml.contains("<hierarchy") {
                return Ok((printed, took));
            }
            if killed(&printed.xml) {
                let holder = self.uiautomation_holder().unwrap_or_else(|| crate::ui::HELD.to_owned());
                return Err(format!("uiautomator's dump was killed: {holder}"));
            }
            last = first_line(&printed.xml).to_owned();
            if !TRANSIENT.iter().any(|t| text.contains(t)) {
                break;
            }
        }
        if let Some(limit) = limit.filter(|l| began.elapsed() >= *l) {
            return Err(format!(
                "uiautomator couldn't dump the screen within `stock_timeout_ms` ({} ms): it waits for the screen to be still, and starting it takes \
                 1 to 2 s. The native backend (`backend: auto` or `native`) reads a moving screen",
                limit.as_millis()
            ));
        }
        // Each such dump waits 10 s for the screen to be still.
        let moving = if last.contains(TRANSIENT[1]) {
            ": something on it keeps moving. The native backend (`backend: auto` or `native`) reads a moving screen"
        } else {
            ""
        };
        Err(format!("uiautomator couldn't dump the screen ({last}){moving}"))
    }

    /// Runs a stock action's `input` lines (`uiautomator_wire::StockInput::script`) off the
    /// host's command line, since they may type a secret. Once they were handed to the shell, any
    /// failure (a nonzero exit, a timeout, a lost connection) may have left part of them done: the
    /// error says so (`ui::MAY_HAVE_RUN`) and never holds the lines. Only a failure to start adb
    /// at all, before anything was sent, is answered as it is.
    pub fn stock_input(&self, script: &str) -> Result<(), String> {
        self.stock_input_within(script, INPUT_LIMIT)
    }

    /// [`Self::stock_input`] for `lines` of keys and text (#5656), allowing each line and character
    /// its time.
    pub fn input_lines(&self, lines: &[String]) -> Result<(), String> {
        let script = lines.join(" && ");
        let units = u32::try_from(lines.len() * 5 + script.len()).unwrap_or(u32::MAX);
        self.stock_input_within(&script, INPUT_LIMIT + INPUT_UNIT.saturating_mul(units))
    }

    fn stock_input_within(&self, script: &str, limit: Duration) -> Result<(), String> {
        let hide = |text: &str| {
            let mut out = text.replace(script, "***");
            for line in script.split(" && ").filter(|l| !l.is_empty()) {
                out = out.replace(line, "***");
            }
            out
        };
        let (ok, text) = match self.shell_unlisted(script, limit) {
            Ok(r) => r,
            Err(e) if e == crate::apps::NO_ADB || e.starts_with("couldn't run ") => return Err(e),
            Err(e) => {
                return Err(format!("{}: `input` failed partway ({})", crate::ui::MAY_HAVE_RUN, first_line(&hide(&e))));
            }
        };
        // `input` prints most of its failures and exits 0.
        let text = hide(&text);
        let why = match sim_core::input::check_output("input", &text) {
            Ok(()) if ok => return Ok(()),
            Ok(()) => first_line(&text).to_owned(),
            Err(why) => why,
        };
        Err(format!("{}: `input` failed partway ({why})", crate::ui::MAY_HAVE_RUN))
    }
}

fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::write_script;

    const FORM: &str = include_str!("../../sim-a11y/testdata/a11y-uiautomator-api36-form.xml");

    /// An adb whose `exec-out` prints the files `answer-1`, `answer-2`... in turn (the last one again
    /// after that) and counts its calls in `calls`.
    fn rig(tag: &str, answers: &[&str]) -> (std::path::PathBuf, Adb) {
        let dir = std::env::temp_dir().join(format!("sa-a11y-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        for (i, a) in answers.iter().enumerate() {
            std::fs::write(dir.join(format!("answer-{}", i + 1)), a).expect("answer");
        }
        let script = r#"d="$(dirname "$0")"
echo "$*" >> "$d/calls"
n=$(wc -l < "$d/calls" | tr -d ' ')
[ -e "$d/answer-$n" ] || n=$(ls "$d" | grep -c '^answer-')
cat "$d/answer-$n"
"#;
        write_script(&dir.join("adb"), script);
        let adb = Adb {
            adb: dir.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: crate::apps::Deadlines::default(),
            native: None,
        };
        (dir, adb)
    }

    fn calls(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    #[test]
    fn a_stock_read_of_a_moving_screen_says_so() {
        let (dir, adb) =
            rig("moving", &["611.19 2076.66\nPhysical size: 720x1280\nPhysical density: 320\nERROR: could not get idle state.\n"]);
        let err = adb.stock_read().expect_err("no dump");
        assert!(err.contains("(ERROR: could not get idle state.): something on it keeps moving"), "{err}");
        assert_eq!(std::fs::read_to_string(dir.join("calls")).expect("calls").lines().count(), ATTEMPTS, "each try is made");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_stock_read_given_a_limit_has_the_device_end_the_dump_and_says_so() {
        let moving = "611.19 2076.66\nPhysical size: 720x1280\nPhysical density: 320\n";
        let (dir, adb) = rig("limit", &[&format!("{moving}ERROR: could not get idle state.\n")]);
        let err = adb.stock_read_within(Some(Duration::from_millis(1))).expect_err("no dump");
        assert!(err.contains("within `stock_timeout_ms` (1 ms)"), "{err}");
        let calls = calls(&dir);
        assert_eq!(calls.len(), 1, "no second try once the limit is over: {calls:?}");
        assert!(calls[0].contains("echo timeout 0.001) uiautomator dump /dev/tty"), "{calls:?}");
        let _ = std::fs::remove_dir_all(dir);
        // Time left: the next try gets what remains, and a still screen is read as ever.
        let (dir, adb) = rig("limit-ok", &[&format!("{moving}ERROR: could not get idle state.\n"), READ_SETTINGS]);
        let (printed, _) = adb.stock_read_within(Some(Duration::from_secs(60))).expect("read");
        assert_eq!(printed.size, Some((720, 1280)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_the_dump_over_exec_out_without_a_file_on_the_device() {
        let (dir, adb) = rig("ok", &[&format!("{FORM}UI hierarchy dumped to: /dev/tty\n")]);
        let tree = adb.a11y_tree().expect("tree");
        assert_eq!(tree.count(), 9);
        assert_eq!(calls(&dir), ["-s emulator-5554 exec-out uiautomator dump --compressed /dev/tty"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_animating_screen_is_tried_again() {
        let (dir, adb) = rig("retry", &["ERROR: null root node returned by UiTestAutomationBridge.\n", FORM]);
        assert!(adb.a11y_tree().is_ok());
        assert_eq!(calls(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dump_that_keeps_failing_says_what_uiautomator_printed() {
        let (dir, adb) = rig("fail", &["ERROR: null root node returned by UiTestAutomationBridge.\n"]);
        let why = adb.a11y_tree().expect_err("no tree");
        assert!(why.contains("null root node"), "{why}");
        assert_eq!(calls(&dir).len(), 3, "three attempts");
        let _ = std::fs::remove_dir_all(dir);
    }

    const READ_SETTINGS: &str = include_str!("../../sim-a11y/testdata/a11y-uiautomator-read-api36-settings.txt");

    #[test]
    fn a_stock_read_is_one_exec_out_of_uptime_size_density_and_an_uncompressed_dump() {
        let (dir, adb) = rig("stock", &[READ_SETTINGS]);
        let (printed, _) = adb.stock_read().expect("read");
        assert_eq!((printed.uptime_ms, printed.size, printed.density), (Some(75_240), Some((720, 1280)), Some(320)));
        assert_eq!(
            calls(&dir),
            [format!("-s emulator-5554 exec-out {}", uiautomator_wire::READ)],
            "not --compressed: the views accessibility ignores are read, as natively"
        );
        assert!(uiautomator_wire::READ.contains("uiautomator dump /dev/tty"), "{}", uiautomator_wire::READ);
        assert_eq!(printed.window, sim_a11y::window_insets::Window::default(), "a read that printed no window manager lines has none");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #4568: the window manager's lines come in the same call, the same one `exec-out`, and a read
    /// whose dump is cut short still gives the frame (without them).
    #[test]
    fn the_window_managers_lines_ride_the_same_exec_out_and_a_cut_one_costs_nothing() {
        use sim_a11y::window_insets::{BEGIN, END, Window};
        let dump = include_str!("../../sim-core/testdata/dumpsys-window-displays-nocutout-api36.txt");
        let kept: String = dump
            .lines()
            .filter(|l| {
                let t = l.trim_start_matches(' ');
                t.starts_with("Display: ")
                    || t.starts_with("DisplayFrames ")
                    || t.starts_with("InsetsSource")
                    || t.starts_with("mDisplayCutout=")
            })
            .map(|l| format!("{l}\n"))
            .collect();
        let whole = format!("{READ_SETTINGS}{BEGIN} sdk=36\n{kept}{END}\n");
        let cut = format!("{READ_SETTINGS}{BEGIN} sdk=36\n{}", &kept[..kept.len() / 2]);
        let (dir, adb) = rig("stock-window", &[&whole, &cut]);
        let (printed, _) = adb.stock_read().expect("read");
        assert_eq!(printed.window, Window { api: Some(36), dump: Some(kept.clone()) });
        assert_eq!((printed.uptime_ms, printed.size, printed.density), (Some(75_240), Some((720, 1280)), Some(320)));
        assert!(printed.xml.starts_with("<?xml") && printed.xml.contains("</hierarchy>"));
        let (printed, _) = adb.stock_read().expect("a cut dump is still a read");
        assert_eq!(printed.window, Window { api: Some(36), dump: None });
        assert_eq!(calls(&dir).len(), 2, "one adb call per capture");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stock_read_killed_by_another_uiautomation_client_says_who_holds_it() {
        let (dir, adb) = rig("killed", &["90.1 1.0\nPhysical size: 720x1280\nPhysical density: 320\nKilled \n"]);
        let why = adb.stock_read().expect_err("busy");
        assert!(why.contains("another UiAutomation client holds") && why.contains("observe_stop"), "{why}");
        let calls = calls(&dir);
        assert_eq!(calls.len(), 2, "not tried again; one probe for the holder: {calls:?}");
        assert!(calls[1].contains("ps -A -o PID,ARGS"), "{calls:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What the device answers about the holder when simee's UI server (pid 4242) runs.
    fn server_holds() -> String {
        format!("api 36\npid 4242 {}\nalive\npushed\n--ps--\n  PID ARGS\n 4242 app_process /system/bin SimeeUi\n", crate::ui::version())
    }

    /// #3188 item 3: with `observe` running, `a11y_tree`'s dump prints nothing; the error names
    /// simee's UI server and how to release it instead of "the dump has no <hierarchy>".
    #[test]
    fn a_dump_while_simees_ui_server_holds_the_connection_names_it() {
        let (dir, adb) = rig("held", &["", &server_holds()]);
        let why = adb.a11y_tree().expect_err("held");
        assert!(why.contains("simee's UI server (pid 4242") && why.contains("observe_stop"), "{why}");
        assert!(!why.contains("<hierarchy>"), "{why}");
        assert_eq!(calls(&dir).len(), 2, "one dump, one probe, no retries");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_killed_dump_names_a_running_uiautomator() {
        let ps = "api 36\npushed\n--ps--\n  PID ARGS\n  301 uiautomator dump /sdcard/x.xml\n";
        let (dir, adb) = rig("held-ua", &["Killed \n", ps]);
        let why = adb.a11y_tree().expect_err("held");
        assert!(why.contains("running now: 301 uiautomator dump"), "{why}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_empty_dump_with_no_holder_says_what_it_did_before() {
        let (dir, adb) = rig("held-none", &["", "api 36\npushed\n--ps--\n  PID ARGS\n    1 init\n"]);
        let why = adb.a11y_tree().expect_err("no tree");
        assert!(why.contains("<hierarchy>") && !why.contains("holds"), "{why}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stock_read_killed_while_simees_ui_server_runs_names_it() {
        let (dir, adb) = rig("killed-server", &["90.1 1.0\nPhysical size: 720x1280\nKilled \n", &server_holds()]);
        let why = adb.stock_read().expect_err("busy");
        assert!(why.contains("killed") && why.contains("pid 4242") && why.contains("observe_stop"), "{why}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stock_input_runs_on_the_shells_input_and_a_failure_may_have_run() {
        let (dir, adb) = rig("input", &[""]);
        adb.stock_input("input tap 1 2 && input text 'secret'").expect("ran");
        assert_eq!(calls(&dir), ["-s emulator-5554 shell -T"], "the lines are on its input, not its command line");
        let _ = std::fs::remove_dir_all(&dir);
        let (dir, mut adb) = rig("input-fails", &[""]);
        write_script(&dir.join("adb"), "echo \"Error: input text 'secret' failed\"; exit 1");
        adb.adb = dir.join("adb");
        let why = adb.stock_input("input text 'secret'").expect_err("failed");
        assert!(why.starts_with(crate::ui::MAY_HAVE_RUN) && !why.contains("secret"), "{why}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stock_input_that_times_out_may_have_run() {
        let (dir, mut adb) = rig("input-slow", &[""]);
        crate::apps::TEST_PIPE_GRACE.set(Some(Duration::from_millis(100)));
        write_script(&dir.join("adb"), "exec sleep 5");
        adb.adb = dir.join("adb");
        let why = adb.stock_input_within("input text 'secret'", Duration::from_millis(300)).expect_err("timed out");
        assert!(why.starts_with(crate::ui::MAY_HAVE_RUN) && why.contains("timed out") && !why.contains("secret"), "{why}");
        let (dir2, mut adb) = rig("input-nospawn", &[""]);
        adb.adb = dir2.join("missing-adb");
        let why = adb.stock_input("input tap 1 2").expect_err("not started");
        assert!(!why.contains(crate::ui::MAY_HAVE_RUN), "nothing was sent: {why}");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(dir2);
    }

    /// #2114: while simee's UI server runs, the tree is read through it and no dump runs (one
    /// would be killed); without it, or when it can't be read, the dump runs as before.
    #[test]
    fn the_tree_is_read_through_the_ui_server_while_it_holds_the_connection() {
        let frame: serde_json::Value =
            serde_json::from_str(include_str!("../../sim-a11y/testdata/a11y-observe-android-api36-permission.json")).expect("json");
        let frame = || sim_a11y::wire::ObserveFrame::from_value(&frame).map_err(|e| e.to_string());
        let dumped = std::cell::Cell::new(0);
        let dump = || {
            dumped.set(dumped.get() + 1);
            uiautomator::parse(FORM)
        };
        let ours = || Ok(Some((36, "v1".to_owned())));
        let (tree, source, layers) = shared_tree("v1", ours, frame, dump).expect("through the server");
        assert!(layers.is_some_and(|l| l.iter().any(|l| l.child.is_some())));
        assert_eq!((source, dumped.get()), (SOURCE_SERVER, 0));
        assert_eq!(tree.native["package"], "com.google.android.permissioncontroller");
        let (tree, source, _) = shared_tree("v1", || Ok(None), || panic!("no server to read"), dump).expect("dumped");
        assert_eq!((source, tree.count(), dumped.get()), (SOURCE_DUMP, 9, 1));
        let (_, source, _) = shared_tree("v1", ours, || Err("connection refused".into()), dump).expect("dumped");
        assert_eq!((source, dumped.get()), (SOURCE_DUMP, 2), "a server going away leaves the dump to name the holder");
        let (_, source, _) = shared_tree("v1", || Err("adb: device offline".into()), || panic!("not probed"), dump).expect("dumped");
        assert_eq!(source, SOURCE_DUMP);
    }

    /// A dump lists no windows: the keyboard over it is the window manager's word.
    #[test]
    fn a_dumps_layers_are_its_trees_with_the_keyboard_over_them() {
        let printed = include_str!("../../sim-a11y/testdata/a11y-uiautomator-read-api36-keyboard.txt");
        let tree = uiautomator::parse(printed).expect("dump");
        let (dir, adb) = rig("layers", &[printed, printed]);
        let (_, text) = adb.run(&["exec-out", uiautomator_wire::window_read()], AROUND_DUMP).expect("printed");
        assert!(calls(&dir)[0].starts_with("-s emulator-5554 exec-out s=$(getprop"), "{:?}", calls(&dir));
        let _ = std::fs::remove_dir_all(dir);
        let layers = dump_layers(&tree, &text).expect("read");
        let keyboard = layers.last().expect("layers");
        assert_eq!((keyboard.kind.as_str(), keyboard.child, keyboard.bounds.y, keyboard.bounds.height), ("keyboard", None, 674, 606));
        assert_eq!(layers.iter().filter(|l| l.child.is_some()).count(), tree.children.len());
        let hidden = dump_layers(&tree, &text.replace("visible=true", "visible=false")).expect("read");
        assert!(hidden.iter().all(|l| l.kind == "part"), "{hidden:?}");
        assert_eq!(dump_layers(&tree, "adb: device offline"), None, "nothing says whether it is up");
    }

    /// #2114: a server another simee build started sends no `extras` flag; reading it would drop
    /// nodes without a word, and a dump would be killed, so the read is refused and says how to fix it.
    #[test]
    fn a_server_of_another_build_is_refused_not_read() {
        let older = || Ok(Some((36, "v0".to_owned())));
        let why = shared_tree("v1", older, || panic!("not read"), || panic!("not dumped")).expect_err("refused");
        assert!(why.contains("version v0") && why.contains("observe_stop"), "{why}");
    }

    /// `backend: native`: a server started for the read is stopped after it, also when the read
    /// failed; one that ran before, or that another caller started meanwhile, is left running.
    #[test]
    fn one_read_stops_only_the_server_it_started() {
        use crate::ui::UiServer;
        let json: serde_json::Value =
            serde_json::from_str(include_str!("../../sim-a11y/testdata/a11y-observe-android-api36-permission.json")).expect("json");
        let log = std::cell::RefCell::new(Vec::new());
        let read = |running: Option<&str>, reused: bool, reads: bool| {
            log.borrow_mut().clear();
            let out = read_once(
                "v1",
                || Ok(running.map(|v| (36, v.to_owned()))),
                || {
                    log.borrow_mut().push("start");
                    Ok(UiServer { pid: 7, api: 36, reused })
                },
                || {
                    log.borrow_mut().push("read");
                    if reads { sim_a11y::wire::ObserveFrame::from_value(&json) } else { Err("no answer".into()) }
                },
                || {
                    log.borrow_mut().push("stop");
                    Err("didn't exit".into())
                },
            );
            (out.map(|(_, source, layers)| (source, layers.is_some())), log.borrow().clone())
        };
        let ok = Ok((SOURCE_SERVER, true));
        assert_eq!(read(None, false, true), (ok.clone(), vec!["start", "read", "stop"]), "a failed stop keeps the tree");
        assert_eq!(read(None, false, false), (Err(Unread::Failed("no answer".into())), vec!["start", "read", "stop"]));
        assert_eq!(read(None, true, true), (ok.clone(), vec!["start", "read"]));
        assert_eq!(read(Some("v1"), false, true), (ok, vec!["read"]));
        let (out, steps) = read(Some("v0"), false, true);
        assert!(matches!(out, Err(Unread::AnotherBuild(e)) if e.contains("version v0")) && steps.is_empty(), "{steps:?}");
    }

    /// `backend: auto`: the dump stands in for a server that couldn't be read, with why, but never
    /// runs against one of another build, which would have it killed.
    #[test]
    fn a_dump_stands_in_for_a_server_that_cannot_be_read() {
        let screen = |source| (uiautomator::parse(FORM).expect("dump"), source, None);
        let source = |out: Result<(Screen, Option<String>), String>| out.map(|((_, source, _), why)| (source, why));
        assert_eq!(source(else_dump(Ok(screen(SOURCE_SERVER)), || panic!("not dumped"))), Ok((SOURCE_SERVER, None)));
        let failed = || Err(Unread::Failed("API 28".into()));
        assert_eq!(source(else_dump(failed(), || Ok(screen(SOURCE_DUMP)))), Ok((SOURCE_DUMP, Some("native failed: API 28".into()))));
        assert_eq!(source(else_dump(failed(), || Err("held".into()))), Err("native failed: API 28; then stock failed: held".into()));
        assert_eq!(source(else_dump(Err(Unread::AnotherBuild("v0".into())), || panic!("not dumped"))), Err("v0".into()));
    }

    #[test]
    fn another_failure_is_reported_at_once() {
        let (dir, adb) = rig("other", &["uiautomator: not found\n"]);
        let why = adb.a11y_tree().expect_err("no tree");
        assert!(why.contains("not found"), "{why}");
        assert_eq!(calls(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
