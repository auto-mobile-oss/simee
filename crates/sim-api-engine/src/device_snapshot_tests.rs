use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use sim_core::scratch::Scratch;
use sim_guest::device_baseline::Rows;

use super::*;

/// A device in memory: each app's data, its settings, and each call that changed it.
#[derive(Default)]
struct Fake {
    apps: RefCell<BTreeMap<String, String>>,
    settings: RefCell<BTreeMap<String, Rows>>,
    calls: RefCell<Vec<String>>,
    locked: Vec<&'static str>,
    front: Option<&'static str>,
    stock: bool,
    refuses: Cell<Option<&'static str>>,
}

impl Fake {
    fn did(&self, call: String) -> Result<(), String> {
        self.calls.borrow_mut().push(call);
        Ok(())
    }
    fn set(&self, ns: &str, key: &str, value: Option<&str>) {
        let mut all = self.settings.borrow_mut();
        let rows = all.entry(ns.to_owned()).or_default();
        match value {
            Some(v) => drop(rows.insert(key.to_owned(), Some(v.to_owned()))),
            None => drop(rows.remove(key)),
        }
    }
    fn app(&self, id: &str, data: &str) {
        self.apps.borrow_mut().insert(id.to_owned(), data.to_owned());
    }
}

impl Target for Fake {
    fn apps(&self) -> Result<BTreeSet<String>, String> {
        Ok(self.apps.borrow().keys().filter(|a| *a != "com.system").cloned().collect())
    }
    fn namespaces(&self) -> &'static [&'static str] {
        &baseline::ANDROID_NAMESPACES
    }
    fn list(&self, ns: &str) -> Result<Rows, String> {
        Ok(self.settings.borrow().get(ns).cloned().unwrap_or_default())
    }
    fn uninstall(&self, _: &str) -> Result<(), String> {
        unreachable!("a restore uninstalls nothing")
    }
    fn clear(&self, _: &str) -> Result<(), String> {
        unreachable!("a restore clears nothing")
    }
    fn put(&self, ns: &str, key: &str, value: &str) -> Result<(), String> {
        if self.refuses.get() == Some("put") {
            return Err("read-only".into());
        }
        self.set(ns, key, Some(value));
        self.did(format!("put {ns}/{key}={value}"))
    }
    fn delete(&self, ns: &str, key: &str) -> Result<(), String> {
        self.set(ns, key, None);
        self.did(format!("delete {ns}/{key}"))
    }
}

impl Source for Fake {
    fn os(&self) -> Result<String, String> {
        Ok("36".into())
    }
    fn export(&self, app: &str, binary: bool, to: &Path) -> Result<Option<String>, String> {
        if self.locked.contains(&app) {
            return Err("needs root".into());
        }
        let data = self.apps.borrow().get(app).cloned().ok_or("isn't installed")?;
        self.did(format!("export {app} binary={binary}"))?;
        std::fs::write(to, format!("{app}\n{data}")).map_err(|e| e.to_string())?;
        Ok(Some("1.0".into()))
    }
    fn import(&self, from: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(from).map_err(|e| e.to_string())?;
        let (app, data) = text.split_once('\n').ok_or("no app")?;
        if self.refuses.get() == Some(if app == "com.a" { "import com.a" } else { "" }) {
            return Err("no space".into());
        }
        self.app(app, data);
        self.did(format!("import {app}"))
    }
    fn front(&self) -> Option<String> {
        self.front.map(str::to_owned)
    }
    fn start(&self, app: &str) -> Result<(), String> {
        self.did(format!("start {app}"))
    }
    fn has_vm(&self) -> bool {
        self.stock
    }
    fn vm(&self, verb: &str, name: &str, timeout: Duration) -> Result<(), String> {
        if !self.stock {
            return Err("can't (#173)".into());
        }
        if self.refuses.get() == Some("vm") {
            return Err("disk full".into());
        }
        self.did(format!("vm {verb} {name} {}", timeout.as_secs()))
    }
}

fn device() -> Fake {
    let f = Fake { front: Some("com.a"), ..Fake::default() };
    f.app("com.a", "saved a");
    f.app("com.b", "saved b");
    f.app("com.system", "saved system");
    f.app(baseline::AUTOMOBILE_DRIVER, "driver");
    f.set("system", "font_scale", Some("1.0"));
    f.set("secure", "android_id", Some("0123"));
    f
}

fn go(f: &Fake, dir: &Path, p: Value) -> Result<Value, String> {
    run(f, "android", "phone", dir, &params(&p)?)
}

fn taken(f: &Fake) -> Vec<String> {
    std::mem::take(&mut *f.calls.borrow_mut())
}

#[test]
fn a_restore_puts_apps_settings_and_the_front_app_back() {
    let dir = Scratch::short("snap-restore");
    let f = device();
    let cap = go(&f, &dir, json!({"action": "capture", "name": "clean"})).expect("capture");
    assert_eq!((&cap["kind"], &cap["apps"], &cap["failed"]), (&json!("data"), &json!(["com.a", "com.b"]), &json!([])), "{cap}");
    assert_eq!(cap["settings_rows"], 2);
    assert_eq!(taken(&f), ["export com.a binary=true", "export com.b binary=true", "start com.a"], "the driver isn't saved");

    f.app("com.a", "changed");
    f.apps.borrow_mut().remove("com.b");
    f.app("com.new", "new");
    f.set("system", "font_scale", Some("2.0"));
    f.set("system", "added", Some("1"));
    f.set("secure", "android_id", Some("ffff"));
    f.set("global", "adb_enabled", Some("1"));
    let out = go(&f, &dir, json!({"action": "restore", "name": "clean"})).expect("restore");
    assert_eq!(taken(&f), ["put system/font_scale=1.0", "delete system/added", "import com.a", "import com.b", "start com.a"]);
    assert_eq!(f.apps.borrow()["com.a"], "saved a");
    assert_eq!(f.apps.borrow()["com.b"], "saved b", "an app removed since is back");
    assert_eq!((&out["clean"], &out["added"], &out["missing"]), (&json!(true), &json!(["com.new"]), &json!([])), "{out}");
    assert_eq!((&out["settings_put"], &out["settings_deleted"], &out["foreground"]), (&json!(1), &json!(1), &json!("com.a")), "{out}");
}

#[test]
fn named_apps_and_each_half_alone() {
    let dir = Scratch::short("snap-parts");
    let f = device();
    let one =
        go(&f, &dir, json!({"action": "capture", "name": "one", "apps": ["com.system", " com.system "], "settings": false})).expect("one");
    assert_eq!((&one["apps"], &one["settings_rows"]), (&json!(["com.system"]), &json!(0)), "{one}");
    assert_eq!(taken(&f), ["export com.system binary=false"], "a system app has data alone, and the front app wasn't stopped");
    f.set("system", "font_scale", Some("2.0"));
    f.apps.borrow_mut().remove("com.b");
    let out = go(&f, &dir, json!({"action": "restore", "name": "one"})).expect("restore");
    assert_eq!((&out["settings_put"], &out["missing"]), (&json!(0), &json!(["com.b"])), "settings not captured aren't touched: {out}");

    let settings = go(&f, &dir, json!({"action": "capture", "name": "rows", "app_data": false})).expect("rows");
    assert_eq!((&settings["apps"], &settings["settings_rows"]), (&json!([]), &json!(2)), "{settings}");
}

#[test]
fn an_app_that_cant_be_saved_is_listed_or_fails_the_capture() {
    let dir = Scratch::short("snap-fail");
    let mut f = device();
    f.locked = vec!["com.b"];
    f.front = Some("com.b");
    let some = go(&f, &dir, json!({"action": "capture", "name": "some"})).expect("some");
    assert_eq!((&some["apps"], &some["failed"]), (&json!(["com.a"]), &json!([{"app": "com.b", "error": "needs root"}])), "{some}");
    let e = go(&f, &dir, json!({"action": "capture", "name": "all", "strict": true})).expect_err("strict");
    assert!(e.contains("1 of 2") && e.contains("com.b: needs root"), "{e}");
    let e = go(&f, &dir, json!({"action": "capture", "name": "none", "apps": ["com.b", "com.gone"]})).expect_err("none");
    assert!(e.contains("0 of 2") && e.contains("com.gone: isn't installed") && e.contains("app_data: false"), "{e}");
    let left: Vec<_> = std::fs::read_dir(dir.join("phone")).expect("dir").flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, ["some"], "a failed capture leaves nothing");
    let started = f.calls.borrow().iter().filter(|c| *c == "start com.b").count();
    assert_eq!(started, 3, "stopped to be saved, the app in front is started again each time");
}

#[test]
fn a_changed_archive_stops_the_restore_before_the_device_is_touched() {
    let dir = Scratch::short("snap-digest");
    let f = device();
    go(&f, &dir, json!({"action": "capture", "name": "clean"})).expect("capture");
    taken(&f);
    f.set("system", "font_scale", Some("2.0"));
    std::fs::write(dir.join("phone/clean/apps/com.b.tar"), "com.b\nedited").expect("edit");
    let e = go(&f, &dir, json!({"action": "restore", "name": "clean"})).expect_err("changed");
    assert!(e.contains("com.b") && e.contains("nothing was restored"), "{e}");
    assert!(taken(&f).is_empty());
}

#[test]
fn a_step_that_fails_is_listed_and_the_rest_still_run() {
    let dir = Scratch::short("snap-step");
    let f = device();
    go(&f, &dir, json!({"action": "capture", "name": "clean"})).expect("capture");
    f.set("system", "font_scale", Some("2.0"));
    f.refuses.set(Some("import com.a"));
    let out = go(&f, &dir, json!({"action": "restore", "name": "clean"})).expect("restore");
    assert_eq!((&out["clean"], &out["apps"], &out["settings_put"]), (&json!(false), &json!(["com.b"]), &json!(1)), "{out}");
    assert_eq!(out["failed"], json!([{"step": "app", "target": "com.a", "error": "no space"}]));
    f.set("system", "font_scale", Some("2.0"));
    f.refuses.set(Some("put"));
    let out = go(&f, &dir, json!({"action": "restore", "name": "clean"})).expect("restore");
    assert_eq!((&out["settings_put"], &out["failed"][0]["target"]), (&json!(0), &json!("system/font_scale")), "{out}");
}

#[test]
fn a_stock_emulator_saves_the_machine_itself() {
    let dir = Scratch::short("snap-vm");
    let mut f = device();
    let e = go(&f, &dir, json!({"action": "capture", "kind": "vm"})).expect_err("simee's");
    assert!(e.contains("#173"), "{e}");
    f.stock = true;
    let cap = go(&f, &dir, json!({"action": "capture", "name": "m", "timeout_s": 90})).expect("capture");
    assert_eq!((&cap["kind"], &cap["apps"]), (&json!("vm"), &json!([])), "{cap}");
    assert!(delete_needs_device(&dir, "phone", "m"));
    let out = go(&f, &dir, json!({"action": "restore", "name": "m"})).expect("restore");
    assert_eq!((&out["kind"], &out["clean"]), (&json!("vm"), &json!(true)), "{out}");
    go(&f, &dir, json!({"action": "delete", "name": "m"})).expect("delete");
    assert_eq!(taken(&f), ["vm save simee.m 90", "vm load simee.m 30", "vm delete simee.m 30"]);
    // Asking for some apps, or for none, is asking for data.
    for p in [json!({"action": "capture", "apps": ["com.a"]}), json!({"action": "capture", "app_data": false})] {
        assert_eq!(go(&f, &dir, p).expect("data")["kind"], "data");
    }
    assert!(go(&f, &dir, json!({"action": "capture", "kind": "vm", "apps": ["com.a"]})).expect_err("both").contains("whole machine"));
    f.refuses.set(Some("vm"));
    assert_eq!(go(&f, &dir, json!({"action": "capture", "name": "full"})).expect_err("full"), "disk full");
    assert!(!dir.join("phone/full").exists());
}

#[test]
fn list_and_delete_need_no_device() {
    let dir = Scratch::short("snap-list");
    assert_eq!(list("phone", &dir).expect("none")["count"], 0);
    let f = device();
    for name in ["b", "a"] {
        go(&f, &dir, json!({"action": "capture", "name": name})).expect("capture");
    }
    let e = go(&f, &dir, json!({"action": "capture", "name": "a"})).expect_err("in use");
    assert!(e.contains("already has a snapshot `a`"), "{e}");
    std::fs::create_dir(dir.join("phone/broken")).expect("dir");
    let l = list("phone", &dir).expect("list");
    let names: Vec<_> = l["snapshots"].as_array().expect("array").iter().map(|s| s["name"].as_str().expect("name")).collect();
    assert_eq!(names, ["a", "b", "broken"]);
    assert!(l["snapshots"][0]["bytes"].as_u64() > Some(0) && l["snapshots"][2]["error"].is_string(), "{l}");
    assert_eq!(list("other", &dir).expect("other")["count"], 0);
    assert!(!delete_needs_device(&dir, "phone", "a"));
    assert_eq!(delete("phone", &dir, "a").expect("delete")["deleted"], true);
    let e = delete("phone", &dir, "a").expect_err("gone");
    assert!(e.contains("no snapshot `a`") && e.contains("it has b, broken"), "{e}");
}

#[test]
fn parameters_that_dont_fit_are_refused() {
    for (p, why) in [
        (json!({"action": "keep"}), "unknown action"),
        (json!({"name": "x"}), "`name` doesn't apply to `list`"),
        (json!({"action": "restore"}), "missing parameter `name`"),
        (json!({"action": "delete"}), "missing parameter `name`"),
        (json!({"action": "restore", "name": "../x"}), "can't name a snapshot"),
        (json!({"action": "restore", "name": "x", "apps": ["a"]}), "`apps` doesn't apply to `restore`"),
        (json!({"action": "capture", "apps": []}), "`apps` is empty"),
        (json!({"action": "capture", "apps": ["../a"]}), "app ids"),
        (json!({"action": "capture", "apps": "a"}), "must be a list"),
        (json!({"action": "capture", "apps": ["a"], "app_data": false}), "saves none"),
        (json!({"action": "capture", "settings": false, "app_data": false}), "nothing to save"),
        (json!({"action": "capture", "kind": "ram"}), "unknown kind"),
        (json!({"action": "capture", "timeout_s": 0}), "1 to 1800"),
        (json!({"action": "capture", "timeout_s": 1801}), "1 to 1800"),
    ] {
        let e = params(&p).expect_err("refused");
        assert!(e.contains(why), "{p}: {e}");
    }
    assert_eq!(params(&json!({})), Ok(Request::List));
    let defaults =
        json!({"action": "restore", "name": "x", "app_data": true, "settings": true, "kind": "auto", "strict": false, "timeout_s": 30});
    assert_eq!(params(&defaults), params(&json!({"action": "restore", "name": "x"})));
}
