//! `widgets` on Android (#3050): an app's home-screen widgets listed, bound, read and removed. Two
//! backends (#2428), per action (`sim_guest::android_widgets` has the rules and the parsing):
//!
//! - `list`: stock is `dumpsys appwidget` over the `adb` binary; native is simee's guest agent
//!   (`sim_android::settings_agent`, from API 30) calling the appwidget service's own dump. Both
//!   read the same text into one result.
//! - `read`: the widgets on screen from the accessibility tree: native is observe's frame through
//!   the device's UI reader (no guest agent needed); stock is `uiautomator dump`.
//! - `bind`, `place` and `remove`: native only; no shell command does any, so stock refuses them
//!   before anything runs. The agent binds and deletes as simee's own host; `place` opens the app,
//!   asks the launcher as the app's uid and presses its add button; `remove` by `name` drags the
//!   widget onto the launcher's Remove target.
//!
//! `list` and `read` never fall back after a native failure: `widgets` is classed as acting
//! (`catalog::effect`), so under `auto` only a failed native check (no agent on this host)
//! runs stock; a failed dump or observe frame is the error.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::gesture::Phase;
use sim_core::platform::Platform;
use sim_guest::android_widgets::{self as w, Action};

use crate::android_ime::{Agent, DeviceAgent};
use crate::observe::{Automation, Reader};

/// The methods this module serves.
pub(crate) const METHODS: &[&str] = &["widgets"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// What a stock path reads: `dumpsys appwidget` and the uiautomator tree.
pub(crate) trait StockGuest {
    fn dump(&self) -> Result<String, String>;
    fn tree(&self) -> Result<Value, String>;
}

impl StockGuest for sim_android::apps::Adb {
    fn dump(&self) -> Result<String, String> {
        let (_, out) = self.shell_output("dumpsys appwidget", self.deadlines.query)?;
        Ok(out)
    }

    fn tree(&self) -> Result<Value, String> {
        serde_json::to_value(self.a11y_tree()?).map_err(|e| e.to_string())
    }
}

/// What `place` and `remove` by name do to the device besides the agent's calls.
pub(crate) trait Home {
    /// Opens the app of `package`.
    fn open(&self, package: &str) -> Result<(), String>;
    /// Asks the launcher to pin `provider`, as `uid`.
    fn pin(&self, provider: &w::Component, uid: u32) -> Result<(), String>;
    fn touch(&self, at: (f64, f64), phase: Phase) -> Result<(), String>;
    /// Goes to the home screen.
    fn home(&self) -> Result<(), String>;
    fn pause(&self, time: Duration);
}

struct DeviceHome<'a> {
    adb: &'a sim_android::apps::Adb,
    device: &'a sim_android::Device,
}

impl Home for DeviceHome<'_> {
    fn open(&self, package: &str) -> Result<(), String> {
        self.adb.launch(package, false).map(drop)
    }
    fn pin(&self, provider: &w::Component, uid: u32) -> Result<(), String> {
        self.adb.pin_widget(provider, uid)
    }
    fn touch(&self, at: (f64, f64), phase: Phase) -> Result<(), String> {
        self.device.touch(at.0, at.1, phase)
    }
    fn home(&self) -> Result<(), String> {
        self.adb.shell_output("input keyevent HOME", self.adb.deadlines.query).map(drop)
    }
    fn pause(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// How long the launcher gets to show its dialog, its Remove target, or the change asked for.
const WAIT: Duration = Duration::from_secs(8);
const POLL: Duration = Duration::from_millis(100);
/// Longer than a long press (500 ms), after which Launcher3 lets a widget be dragged.
const HOLD: Duration = Duration::from_millis(900);
const STEP: Duration = Duration::from_millis(16);
/// How many looks a moving screen gets to come to rest (2 s of [`POLL`]).
const REST: usize = 20;

/// Polls `look` until it finds something, for [`WAIT`].
fn until<T>(home: &impl Home, mut look: impl FnMut() -> Result<Option<T>, String>) -> Result<Option<T>, String> {
    let tries = WAIT.as_millis() / POLL.as_millis();
    for _ in 0..tries {
        if let Some(found) = look()? {
            return Ok(Some(found));
        }
        home.pause(POLL);
    }
    Ok(None)
}

/// What `look` answers once it answers the same twice in a row: the launcher slides its pages in, and
/// a widget still moving is not where it was read. The last answer after [`REST`] looks.
fn at_rest<T: PartialEq>(home: &impl Home, mut look: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let mut last = look()?;
    for _ in 0..REST {
        home.pause(POLL);
        let now = look()?;
        if now == last {
            return Ok(now);
        }
        last = now;
    }
    Ok(last)
}

/// `place`: the app in front, the request, the launcher's add button, then the id its host bound.
fn place(
    provider: &w::Component,
    agent: &impl Agent,
    home: &impl Home,
    observe: &mut dyn FnMut() -> Result<Value, String>,
) -> Result<Value, String> {
    let before = agent_dump(agent)?;
    let uid = w::placeable(&before, provider)?.uid;
    let had = w::placed_ids(&before, provider);
    home.open(&provider.package)?;
    home.pin(provider, uid)?;
    let id = press_add(provider, &had, agent, home, observe).inspect_err(|_| {
        // Not left under the launcher's dialog.
        let _ = home.home();
    })?;
    home.home()?;
    // The widget may be on another page than the one Home shows: whatever shows, at rest.
    let mut looks = 0;
    at_rest(home, || {
        looks += 1;
        let shown = w::on_screen(&observe()?, None);
        // Off the edge while the page slides in: not at rest yet.
        let sliding = shown.is_empty() || shown.iter().any(|x| x.bounds["width"].as_f64().is_none_or(|n| n <= 0.0));
        Ok((sliding.then_some(looks), shown))
    })?;
    let host = agent_dump(agent)?.widgets.into_iter().find(|x| x.id == id).map(|x| json!({"package": x.host_package, "id": x.host_id}));
    Ok(json!({"id": id, "provider": provider.flat(), "host": host, "on_home_screen": true}))
}

/// Presses the add button of the launcher's dialog once it has slid in, and waits for the id its host
/// binds, one not in `had`.
fn press_add(
    provider: &w::Component,
    had: &[i32],
    agent: &impl Agent,
    home: &impl Home,
    observe: &mut dyn FnMut() -> Result<Value, String>,
) -> Result<i32, String> {
    let unknown = || format!("the launcher took the request for {} but showed no dialog simee knows", provider.flat());
    until(home, || Ok(w::add_button(&observe()?)))?.ok_or_else(unknown)?;
    let add = at_rest(home, || Ok(w::add_button(&observe()?)))?.ok_or_else(unknown)?;
    home.touch(add, Phase::Down)?;
    home.pause(STEP * 3);
    home.touch(add, Phase::Up)?;
    until(home, || Ok(w::placed_ids(&agent_dump(agent)?, provider).into_iter().find(|id| !had.contains(id))))?
        .ok_or_else(|| format!("the launcher didn't bind {} after its add button (is there room on the home screen?)", provider.flat()))
}

/// `remove` by name: a hold, a drag onto the launcher's Remove target, and the widget gone from the
/// screen. Whatever fails while the finger is down puts the widget back where it was first.
fn remove_named(name: &str, home: &impl Home, observe: &mut dyn FnMut() -> Result<Value, String>) -> Result<Value, String> {
    let from = at_rest(home, || Ok(w::named_center(&observe()?, name)))??;
    home.touch(from, Phase::Down)?;
    let drag = |observe: &mut dyn FnMut() -> Result<Value, String>| -> Result<(f64, f64), String> {
        home.pause(HOLD);
        // Past the touch slop: the launcher shows its targets once the widget moves.
        glide(home, from, (from.0 + 40.0, from.1 + 60.0))?;
        let to = until(home, || Ok(w::remove_target(&observe()?)))?.ok_or_else(|| {
            format!("the launcher showed no Remove target while `{name}` was dragged (simee knows Launcher3's); the widget was put back")
        })?;
        glide(home, (from.0 + 40.0, from.1 + 60.0), to)?;
        // The target takes a drop once it has seen the finger on it.
        home.pause(STEP * 12);
        Ok(to)
    };
    match drag(observe) {
        Ok(to) => home.touch(to, Phase::Up)?,
        Err(e) => {
            let _ = home.touch(from, Phase::Move);
            home.pause(STEP * 12);
            let _ = home.touch(from, Phase::Up);
            return Err(e);
        }
    }
    // The launcher shows no widget at all for a moment as it leaves the drag: judged once it has, at rest.
    until(home, || Ok(w::remove_target(&observe()?).is_none().then_some(())))?;
    if !at_rest(home, || Ok(w::on_screen(&observe()?, Some(name))))?.is_empty() {
        return Err(format!("`{name}` is still on screen after the drop on the Remove target"));
    }
    Ok(json!({"name": name, "removed": true}))
}

/// Moves the finger from `from` to `to` in small steps, two to a [`STEP`]: a move for every frame of a 120 Hz display.
fn glide(home: &impl Home, from: (f64, f64), to: (f64, f64)) -> Result<(), String> {
    const STEPS: u32 = 20;
    for i in 1..=STEPS {
        let t = f64::from(i) / f64::from(STEPS);
        home.touch((from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t), Phase::Move)?;
        home.pause(STEP / 2);
    }
    Ok(())
}

/// The native list: the agent's dump of the appwidget service.
fn agent_dump(agent: &impl Agent) -> Result<w::Dump, String> {
    let reply = agent.request(&w::dump_request())?;
    let text = reply["output"].as_str().ok_or_else(|| format!("the guest agent's appwidget dump has no output: {reply}"))?;
    w::parse_dump(text)
}

/// `action` on the native path: the agent for the service calls, `observe` for what is on screen.
pub(crate) fn native(
    action: &Action,
    agent: &impl Agent,
    home: &impl Home,
    observe: &mut dyn FnMut() -> Result<Value, String>,
) -> Result<Value, String> {
    match action {
        Action::Place { provider } => place(provider, agent, home, observe),
        Action::RemoveNamed { name } => remove_named(name, home, observe),
        Action::List { package } => Ok(w::list_json(&agent_dump(agent)?, package.as_deref())),
        Action::Read { name } => Ok(w::read_json(&w::on_screen(&observe()?, name.as_deref()))),
        Action::Bind { provider } => {
            let reply = agent.request(&w::bind_request(provider))?;
            w::bind_result(&reply, provider)
        }
        Action::Remove { id } => {
            w::check_remove(&agent_dump(agent)?, *id)?;
            agent.request(&w::delete_request(*id))?;
            // The service ignores an id the caller doesn't host: the dump says whether it went.
            if agent_dump(agent)?.widgets.iter().any(|x| x.id == *id) {
                return Err(format!("widget {id} is still bound after simee's host deleted it"));
            }
            Ok(json!({"id": id, "removed": true}))
        }
    }
}

/// `action` on the stock path (`list` and `read`; the others were refused by its check).
pub(crate) fn stock(action: &Action, guest: &impl StockGuest) -> Result<Value, String> {
    match action {
        Action::List { package } => Ok(w::list_json(&w::parse_dump(&guest.dump()?)?, package.as_deref())),
        Action::Read { name } => Ok(w::read_json(&w::on_screen(&guest.tree()?, name.as_deref()))),
        other => Err(other.no_stock()),
    }
}

/// Runs `widgets` on the Android device `udid` by the `backend` its parameters ask for.
pub(crate) fn call(s: &mut crate::Session, platform: Platform, udid: &str, p: &Value) -> Result<Value, String> {
    if platform != Platform::Android {
        return Err("`widgets` is Android's; iOS widgets are #2519".to_owned());
    }
    let action = Action::parse(p)?;
    let android = s.android.backend().clone();
    let d = android.device(udid)?;
    let reader: &mut dyn Reader = s.observe.reader(Platform::Android);
    let mut ctx = reader;
    crate::backend::run(
        "widgets",
        Platform::Android,
        p,
        &mut ctx,
        |_| d.api_level(&android),
        (
            |_: &mut &mut dyn Reader| -> Result<DeviceAgent<'_>, String> {
                let adb = d.adb(&android)?;
                // `read` is observe's frame alone, and `remove` by name that and touches: neither needs
                // an agent to be supplied on this host.
                if !matches!(action, Action::Read { .. } | Action::RemoveNamed { .. }) {
                    sim_android::settings_agent::available(&android)?;
                }
                Ok(DeviceAgent { adb, android: &android })
            },
            |r: &mut &mut dyn Reader, agent| {
                let home = DeviceHome { adb: &agent.adb, device: &d };
                native(&action, &agent, &home, &mut || r.observe(udid, Automation::Default))
            },
        ),
        (
            |_: &mut &mut dyn Reader| {
                if !action.has_stock() {
                    return Err(action.no_stock());
                }
                d.adb_stock(&android)
            },
            |_: &mut &mut dyn Reader, adb| stock(&action, &adb),
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const DUMP: &str = include_str!("../../sim-guest/testdata/dumpsys-appwidget-api35.txt");

    /// An agent that answers the dump from `dumps` in turn and records every request.
    struct Fake {
        dumps: RefCell<Vec<String>>,
        seen: RefCell<Vec<Value>>,
        bound: bool,
    }

    impl Fake {
        fn new(dumps: &[&str]) -> Fake {
            Fake { dumps: RefCell::new(dumps.iter().map(|d| (*d).to_owned()).collect()), seen: RefCell::default(), bound: true }
        }
    }

    impl Agent for Fake {
        fn request(&self, req: &Value) -> Result<Value, String> {
            self.seen.borrow_mut().push(req.clone());
            match req["op"].as_str() {
                Some("svc") => {
                    let mut dumps = self.dumps.borrow_mut();
                    let text = if dumps.len() > 1 { dumps.remove(0) } else { dumps[0].clone() };
                    Ok(json!({"ok": true, "output": text, "code": null}))
                }
                _ if req["action"] == "bind" => Ok(json!({"ok": true, "id": 9, "bound": self.bound})),
                _ => Ok(json!({"ok": true})),
            }
        }
    }

    struct Stock;

    impl StockGuest for Stock {
        fn dump(&self) -> Result<String, String> {
            Ok(DUMP.to_owned())
        }
        fn tree(&self) -> Result<Value, String> {
            Ok(json!({"native": {"class": "com.android.launcher3.widget.LauncherAppWidgetHostView"}, "label": "Digital",
                "bounds": {"x": 0, "y": 0, "width": 10, "height": 10},
                "children": [{"label": "8:16", "native": {"class": "android.widget.TextView"}, "children": []}]}))
        }
    }

    fn no_observe() -> Result<Value, String> {
        panic!("only `read` observes")
    }

    /// A home screen that records what is done to it: `clock` ticks with every pause.
    #[derive(Default)]
    struct Screen {
        done: RefCell<Vec<String>>,
        down: RefCell<Option<(f64, f64)>>,
        no_uid: bool,
    }

    impl Home for Screen {
        fn open(&self, package: &str) -> Result<(), String> {
            self.done.borrow_mut().push(format!("open {package}"));
            Ok(())
        }
        fn pin(&self, provider: &w::Component, uid: u32) -> Result<(), String> {
            self.done.borrow_mut().push(format!("pin {} as {uid}", provider.class));
            if self.no_uid { Err("simee can't run as it".into()) } else { Ok(()) }
        }
        fn touch(&self, at: (f64, f64), phase: Phase) -> Result<(), String> {
            let ends = matches!(phase, Phase::Up);
            *self.down.borrow_mut() = (!ends).then_some(at);
            if !matches!(phase, Phase::Move) {
                self.done.borrow_mut().push(format!("{phase:?} {} {}", at.0, at.1));
            }
            Ok(())
        }
        fn home(&self) -> Result<(), String> {
            self.done.borrow_mut().push("home".into());
            Ok(())
        }
        fn pause(&self, _: Duration) {}
    }

    fn node(class: &str, x: i64, children: Vec<Value>) -> Value {
        json!({"native": {"class": class}, "bounds": {"x": x, "y": 0, "width": 100, "height": 100}, "children": children})
    }

    fn window(children: Vec<Value>) -> Value {
        json!({"windows": [{"root": node("android.widget.FrameLayout", 0, children)}]})
    }

    fn digital() -> Value {
        let mut n = node("com.android.launcher3.widget.LauncherAppWidgetHostView", 0, vec![]);
        n["label"] = json!("Digital");
        n
    }

    #[test]
    fn place_asks_as_the_app_and_presses_the_launchers_button() {
        let provider =
            w::Component::parse("com.google.android.deskclock/com.android.alarmclock.DigitalAppWidgetProvider").expect("component");
        let more = DUMP.replace("  [0] id=2\n", "  [0] id=12\n");
        let screen = Screen::default();
        let mut looks = 0;
        let mut dialog = || {
            looks += 1;
            let button = |x| node("android.widget.Button", x, vec![]);
            // The dialog comes up after a moment.
            Ok(if looks < 3 { window(vec![]) } else { window(vec![node("a.WidgetCell", 0, vec![]), button(0), button(200)]) })
        };
        let placed =
            native(&Action::Place { provider: provider.clone() }, &Fake::new(&[DUMP, DUMP, &more]), &screen, &mut dialog).expect("placed");
        assert_eq!((&placed["id"], &placed["on_home_screen"]), (&json!(12), &json!(true)));
        assert_eq!(placed["host"]["package"], "com.google.android.apps.nexuslauncher");
        assert_eq!(
            *screen.done.borrow(),
            [
                "open com.google.android.deskclock",
                "pin com.android.alarmclock.DigitalAppWidgetProvider as 10151",
                "Down 250 50",
                "Up 250 50",
                "home"
            ]
        );
        let screen = Screen { no_uid: true, ..Screen::default() };
        let e = native(&Action::Place { provider }, &Fake::new(&[DUMP]), &screen, &mut no_observe).expect_err("no uid");
        assert!(e.contains("can't run as it"), "{e}");
    }

    #[test]
    fn remove_by_name_drops_on_the_target_or_puts_the_widget_back() {
        let action = Action::RemoveNamed { name: "Digital".into() };
        let screen = Screen::default();
        let target = || {
            let mut n = node("android.widget.TextView", 300, vec![]);
            n["identifier"] = json!("com.android.launcher3:id/delete_target_text");
            n
        };
        // The target is there while the finger holds a widget; let go over it, the widget is gone.
        let mut held = false;
        let mut look = || {
            let down = screen.down.borrow().is_some();
            held |= down;
            Ok(window(if down {
                vec![digital(), target()]
            } else if held {
                vec![]
            } else {
                vec![digital()]
            }))
        };
        let gone = native(&action, &Fake::new(&[DUMP]), &screen, &mut look).expect("removed");
        assert_eq!(gone, json!({"name": "Digital", "removed": true}));
        assert_eq!(*screen.done.borrow(), ["Down 50 50", "Up 350 50"]);

        let screen = Screen::default();
        let e = native(&action, &Fake::new(&[DUMP]), &screen, &mut || Ok(window(vec![digital()]))).expect_err("no target");
        assert!(e.contains("put back"), "{e}");
        assert_eq!(*screen.done.borrow(), ["Down 50 50", "Up 50 50"]);
        assert!(stock(&action, &Stock).expect_err("no stock").contains("by a drag"));
    }

    #[test]
    fn native_and_stock_list_alike() {
        let action = Action::List { package: Some("com.google.android.deskclock".into()) };
        let native = native(&action, &Fake::new(&[DUMP]), &Screen::default(), &mut no_observe).expect("native");
        let stock = stock(&action, &Stock).expect("stock");
        assert_eq!(native, stock);
        assert_eq!(native["count"], 2);
    }

    #[test]
    fn native_read_is_the_observe_frame_and_stock_reads_uiautomator() {
        let frame = json!({"windows": [{"id": 2, "root": Stock.tree().expect("tree")}]});
        let action = Action::Read { name: Some("Digital".into()) };
        let n = native(&action, &Fake::new(&[DUMP]), &Screen::default(), &mut || Ok(frame.clone())).expect("native");
        assert_eq!(n, stock(&action, &Stock).expect("stock"));
        assert_eq!(n["widgets"][0]["texts"], json!(["8:16"]));
    }

    #[test]
    fn bind_and_remove_go_through_the_agent_and_stock_refuses_them() {
        let provider =
            w::Component::parse("com.google.android.deskclock/com.android.alarmclock.DigitalAppWidgetProvider").expect("component");
        let fake = Fake::new(&[DUMP]);
        let bound = native(&Action::Bind { provider: provider.clone() }, &fake, &Screen::default(), &mut no_observe).expect("bind");
        assert_eq!(bound["id"], 9);
        assert_eq!(fake.seen.borrow()[0]["action"], "bind");
        let refused = Fake { bound: false, ..Fake::new(&[DUMP]) };
        assert!(native(&Action::Bind { provider }, &refused, &Screen::default(), &mut no_observe).is_err());

        // The launcher's widget is refused before any delete is sent.
        let fake = Fake::new(&[DUMP]);
        let e = native(&Action::Remove { id: 2 }, &fake, &Screen::default(), &mut no_observe).expect_err("launcher's");
        assert!(e.contains("Remove target"), "{e}");
        assert!(fake.seen.borrow().iter().all(|r| r["op"] == "svc"));

        // simee's own id: deleted, then checked gone.
        let mine = DUMP.replace(
            "hostId:1024, pkg:com.google.android.apps.nexuslauncher}\n    provider",
            "hostId:20974, pkg:com.android.shell}\n    provider",
        );
        let gone = DUMP.replace("  [0] id=2\n", "  [0] id=200\n");
        let fake = Fake::new(&[&mine, &gone]);
        assert_eq!(
            native(&Action::Remove { id: 2 }, &fake, &Screen::default(), &mut no_observe).expect("removed"),
            json!({"id": 2, "removed": true})
        );
        assert_eq!(fake.seen.borrow()[1], json!({"op": "widgets", "action": "delete", "package": "com.android.shell", "id": 2}));
        let fake = Fake::new(&[&mine]);
        assert!(
            native(&Action::Remove { id: 2 }, &fake, &Screen::default(), &mut no_observe).expect_err("still there").contains("still bound")
        );

        assert!(stock(&Action::Remove { id: 2 }, &Stock).expect_err("no stock").contains("no stock command"));
    }
}
