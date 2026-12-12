//! `widgets` on Android (#3050): an app's home-screen widgets listed, bound, read and removed. Two
//! backends (#2428), per action (`sim_core::android_widgets` has the rules and the parsing):
//!
//! - `list`: stock is `dumpsys appwidget` over the `adb` binary; native is simee's guest agent
//!   (`sim_android::settings_agent`, from API 30) calling the appwidget service's own dump. Both
//!   read the same text into one result.
//! - `read`: the widgets on screen from the accessibility tree: native is observe's frame through
//!   the device's UI reader (no guest agent needed); stock is `uiautomator dump`.
//! - `bind` and `remove`: native only (the agent binds and deletes as simee's own host); no shell
//!   command does either, so stock refuses them before anything runs.
//!
//! `list` and `read` never fall back after a native failure: `widgets` is classed as acting
//! (`catalog::effect`), so under `auto` only a failed native check (no agent on this host)
//! runs stock; a failed dump or observe frame is the error.
//!
//! Placing a widget on a launcher's home screen is not here: see `docs/api.md`'s `widgets` row.

use serde_json::Value;
use sim_core::android_widgets::{self as w, Action};
use sim_core::platform::Platform;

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

/// The native list: the agent's dump of the appwidget service.
fn agent_dump(agent: &impl Agent) -> Result<w::Dump, String> {
    let reply = agent.request(&w::dump_request())?;
    let text = reply["output"].as_str().ok_or_else(|| format!("the guest agent's appwidget dump has no output: {reply}"))?;
    w::parse_dump(text)
}

/// `action` on the native path: the agent for the service calls, `observe` for what is on screen.
pub(crate) fn native(action: &Action, agent: &impl Agent, observe: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    match action {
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
            Ok(serde_json::json!({"id": id, "removed": true}))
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
                // `read` is observe's frame alone: it needs no agent to be supplied on this host.
                if !matches!(action, Action::Read { .. }) {
                    sim_android::settings_agent::available(&android)?;
                }
                Ok(DeviceAgent { adb, android: &android })
            },
            |r: &mut &mut dyn Reader, agent| native(&action, &agent, || r.observe(udid, Automation::Default)),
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

    use serde_json::{Value, json};

    use super::*;

    const DUMP: &str = include_str!("../../sim-core/testdata/dumpsys-appwidget-api35.txt");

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

    #[test]
    fn native_and_stock_list_alike() {
        let action = Action::List { package: Some("com.google.android.deskclock".into()) };
        let native = native(&action, &Fake::new(&[DUMP]), no_observe).expect("native");
        let stock = stock(&action, &Stock).expect("stock");
        assert_eq!(native, stock);
        assert_eq!(native["count"], 2);
    }

    #[test]
    fn native_read_is_the_observe_frame_and_stock_reads_uiautomator() {
        let frame = json!({"windows": [{"id": 2, "root": Stock.tree().expect("tree")}]});
        let action = Action::Read { name: Some("Digital".into()) };
        let n = native(&action, &Fake::new(&[DUMP]), || Ok(frame)).expect("native");
        assert_eq!(n, stock(&action, &Stock).expect("stock"));
        assert_eq!(n["widgets"][0]["texts"], json!(["8:16"]));
    }

    #[test]
    fn bind_and_remove_go_through_the_agent_and_stock_refuses_them() {
        let provider =
            sim_core::android_widgets::Component::parse("com.google.android.deskclock/com.android.alarmclock.DigitalAppWidgetProvider")
                .expect("component");
        let fake = Fake::new(&[DUMP]);
        let bound = native(&Action::Bind { provider: provider.clone() }, &fake, no_observe).expect("bind");
        assert_eq!(bound["id"], 9);
        assert_eq!(fake.seen.borrow()[0]["action"], "bind");
        let refused = Fake { bound: false, ..Fake::new(&[DUMP]) };
        assert!(native(&Action::Bind { provider }, &refused, no_observe).is_err());

        // The launcher's widget is refused before any delete is sent.
        let fake = Fake::new(&[DUMP]);
        let e = native(&Action::Remove { id: 2 }, &fake, no_observe).expect_err("launcher's");
        assert!(e.contains("Remove target"), "{e}");
        assert!(fake.seen.borrow().iter().all(|r| r["op"] == "svc"));

        // simee's own id: deleted, then checked gone.
        let mine = DUMP.replace(
            "hostId:1024, pkg:com.google.android.apps.nexuslauncher}\n    provider",
            "hostId:20974, pkg:com.android.shell}\n    provider",
        );
        let gone = DUMP.replace("  [0] id=2\n", "  [0] id=200\n");
        let fake = Fake::new(&[&mine, &gone]);
        assert_eq!(native(&Action::Remove { id: 2 }, &fake, no_observe).expect("removed"), json!({"id": 2, "removed": true}));
        assert_eq!(fake.seen.borrow()[1], json!({"op": "widgets", "action": "delete", "package": "com.android.shell", "id": 2}));
        let fake = Fake::new(&[&mine]);
        assert!(native(&Action::Remove { id: 2 }, &fake, no_observe).expect_err("still there").contains("still bound"));

        assert!(stock(&Action::Remove { id: 2 }, &Stock).expect_err("no stock").contains("no stock command"));
    }
}
