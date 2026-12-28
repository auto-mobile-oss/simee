//! `device_resources` on Android (#2519): optional system apps disabled for the current user, the
//! animation scales and screensaver settings, and the backup manager. What each was before simee's first
//! change is kept in the AVD's `simee/resources.json`, which `restore` puts back exactly.
//!
//! Two backends (#2428): stock is adb's shell (`cmd package`, `settings`), native simee's guest agent (the
//! same service commands and the provider, no shell, from API 30). The app in front and the backup manager
//! have no service command: both paths ask `dumpsys` and `bmgr` over adb.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::device_resources::{self as res, Parts, Request, Resource, State};
use sim_core::platform::Platform;
use sim_core::settings_provider::{Namespace, Request as Setting};

use crate::android_fault::Shell;
use crate::android_system::Guest;

const RECORD_FILE: &str = "resources.json";

/// What each part was before simee's first change, by resource and part: a package's enabled setting, a
/// setting's value (null when unset), `true` or `false` for the backup manager.
type Record = BTreeMap<String, BTreeMap<String, Value>>;

/// The refusals the parameters alone earn.
pub(crate) fn early(p: &Value) -> Result<(), String> {
    Request::parse(Platform::Android, p).map(drop)
}

fn words(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_owned).collect()
}

/// `line`'s output; a failure is an error with its words.
fn ask(sh: &(impl Shell + ?Sized), line: &str) -> Result<String, String> {
    match sh.run(&words(line))? {
        (out, Some(0)) => Ok(out),
        (out, _) => Err(format!("`{line}` failed: {}", out.trim())),
    }
}

struct Phone<'a, G> {
    guest: &'a G,
    /// adb's shell, for what isn't a service's command.
    adb: &'a dyn Shell,
    user: u32,
}

/// What the image has and what is disabled, read once for all the packages.
struct Packages {
    installed: std::collections::BTreeSet<String>,
    disabled: std::collections::BTreeSet<String>,
}

impl<G: Guest> Phone<'_, G> {
    fn packages(&self) -> Result<Packages, String> {
        let list =
            |flag: &str| ask(self.guest, &format!("cmd package list packages {flag} --user {}", self.user)).map(|o| res::packages(&o));
        Ok(Packages { installed: list("-s")?, disabled: list("-d")? })
    }

    fn setting(&self, action: &str, ns: Namespace, key: &str, value: Option<&str>) -> Result<Value, String> {
        let value = value.map(Value::from);
        self.guest.setting(&Setting::parse(action, ns.as_str(), Some(key), value.as_ref(), None)?)
    }

    fn backup(&self) -> Result<bool, String> {
        let out = ask(self.adb, &format!("bmgr --user {} enabled", self.user))?;
        res::backup_enabled(&out).ok_or_else(|| format!("`bmgr enabled` answered {}", out.trim()))
    }

    fn parts(&self, r: &Resource, packages: &Packages) -> Result<BTreeMap<&'static str, State>, String> {
        let on = |on: bool| if on { State::On } else { State::Off };
        Ok(match r.parts {
            Parts::Packages(names) => names
                .iter()
                .map(|n| (*n, if packages.installed.contains(*n) { on(!packages.disabled.contains(*n)) } else { State::Missing }))
                .collect(),
            Parts::Settings(ns, keys) => {
                let read = |key: &&'static str| {
                    let value = self.setting("get", ns, key, None)?;
                    // Unset reads as the platform's default, which is on.
                    let zero = value["value"].as_str().and_then(|v| v.trim().parse::<f64>().ok()) == Some(0.0);
                    Ok::<_, String>((*key, on(!zero)))
                };
                keys.iter().map(read).collect::<Result<_, _>>()?
            }
            Parts::Backup => [("backup", on(self.backup()?))].into(),
            Parts::Jobs(_) => BTreeMap::new(),
        })
    }

    /// `part`'s value now, as the record keeps it.
    fn value(&self, r: &Resource, part: &str) -> Result<Value, String> {
        match r.parts {
            Parts::Settings(ns, _) => Ok(self.setting("get", ns, part, None)?["value"].clone()),
            Parts::Backup => self.backup().map(Value::from),
            _ => {
                let dump = ask(self.guest, &format!("cmd package dump {part}"))?;
                let n = res::enabled_setting(&dump, self.user).ok_or_else(|| format!("{part}'s state isn't in `cmd package dump`"))?;
                Ok(n.into())
            }
        }
    }

    fn write(&self, r: &Resource, part: &str, value: &Value) -> Result<(), String> {
        match r.parts {
            Parts::Settings(ns, _) => match value.as_str() {
                Some(v) => self.setting("put", ns, part, Some(v)).map(drop),
                None => self.setting("delete", ns, part, None).map(drop),
            },
            Parts::Backup => ask(self.adb, &format!("bmgr --user {} enable {}", self.user, value.as_bool().unwrap_or_default())).map(drop),
            _ => {
                let n =
                    value.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(|| format!("{part}: {value} isn't an enabled setting"))?;
                ask(self.guest, &format!("cmd package {} --user {} {part}", res::enabled_verb(n), self.user)).map(drop)
            }
        }
    }

    /// The value that makes `part` on or off.
    fn wanted(r: &Resource, on: bool) -> Value {
        match r.parts {
            Parts::Settings(..) => json!(if on { "1" } else { "0" }),
            Parts::Backup => json!(on),
            // As AutoMobile: enabled, or disabled for the user.
            _ => json!(if on { 1 } else { 3 }),
        }
    }

    /// Why one of `packages` has to stay: the app in front, a role's holder, the keyboard or a running
    /// accessibility service.
    fn in_use(&self, packages: &[&str]) -> Result<(), String> {
        let front = ask(self.adb, "dumpsys activity activities")?;
        let secure = |key: &str| {
            Ok::<_, String>(self.setting("get", Namespace::Secure, key, None)?["value"].as_str().unwrap_or_default().to_owned())
        };
        let (keyboard, services) = (secure("default_input_method")?, secure("enabled_accessibility_services")?);
        let mut holders = Vec::new();
        for role in res::ROLES {
            let out = ask(self.guest, &format!("cmd role get-role-holders --user {} android.app.role.{role}", self.user))?;
            holders.extend(out.split_whitespace().map(|h| (h.to_owned(), role)));
        }
        for package in packages {
            let service = format!("{package}/");
            let why = if res::in_front(&front, package) {
                "the app in front".to_owned()
            } else if let Some((_, role)) = holders.iter().find(|(h, _)| h == package) {
                format!("the device's {} app", role.to_lowercase())
            } else if keyboard.starts_with(&service) {
                "the keyboard".to_owned()
            } else if services.split(':').any(|s| s.starts_with(&service)) {
                "a running accessibility service".to_owned()
            } else {
                continue;
            };
            return Err(format!("{package} is {why}; it stays on"));
        }
        Ok(())
    }
}

fn read_record(path: &Path) -> Result<Record, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{} can't be read: {e}; remove it to start over", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Record::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Written whole, before the change it is the way back from; an empty one removes the file.
fn write_record(path: &Path, record: &Record) -> Result<(), String> {
    let at = |e: std::io::Error| format!("{}: {e}", path.display());
    if record.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(at(e)),
            _ => Ok(()),
        };
    }
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    let text = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).map_err(at)
}

fn run<G: Guest>(phone: &Phone<'_, G>, path: &Path, req: &Request) -> Result<Value, String> {
    let packages = phone.packages()?;
    let states = |resources: &[&'static Resource], packages: &Packages| {
        resources.iter().map(|r| phone.parts(r, packages)).collect::<Result<Vec<_>, _>>()
    };
    let mut record = read_record(path)?;
    let shown =
        if req.restore { res::ANDROID.iter().filter(|r| record.contains_key(r.name)).collect() } else { req.shown(Platform::Android) };
    let before = states(&shown, &packages)?;
    let changing = req.restore || !req.set.is_empty();
    if req.restore {
        for r in &shown {
            for (part, value) in record.get(r.name).cloned().unwrap_or_default() {
                if phone.value(r, &part)? != value {
                    phone.write(r, &part, &value)?;
                }
                let now = phone.value(r, &part)?;
                if now != value {
                    return Err(format!("{part} reads {now} after {value} was put back"));
                }
            }
            record.remove(r.name);
            write_record(path, &record)?;
        }
    } else {
        for ((r, _), parts) in req.set.iter().zip(&before) {
            if State::of(parts.values().copied()) == State::Missing {
                return Err(format!("this image has no `{}`", r.name));
            }
        }
        let going = |(_, on): &&(&'static Resource, bool)| !on;
        let off: Vec<&str> = req
            .set
            .iter()
            .filter(going)
            .flat_map(|(r, _)| if let Parts::Packages(names) = r.parts { names } else { &[] })
            .copied()
            .filter(|n| packages.installed.contains(*n) && !packages.disabled.contains(*n))
            .collect();
        if !off.is_empty() {
            phone.in_use(&off)?;
        }
        for ((r, on), parts) in req.set.iter().zip(&before) {
            let goal = if *on { State::On } else { State::Off };
            for (part, _) in parts.iter().filter(|(_, s)| **s != State::Missing && **s != goal) {
                let was = phone.value(r, part)?;
                record.entry(r.name.to_owned()).or_default().entry((*part).to_owned()).or_insert(was);
                write_record(path, &record)?;
                phone.write(r, part, &Phone::<G>::wanted(r, *on))?;
            }
        }
    }
    let after = if changing { states(&shown, &phone.packages()?)? } else { before.clone() };
    let whole = |parts: &BTreeMap<&str, State>| State::of(parts.values().copied());
    for ((r, on), parts) in req.set.iter().zip(&after) {
        if whole(parts) != if *on { State::On } else { State::Off } {
            let left: Vec<String> = parts.iter().map(|(p, s)| format!("{p} {}", s.name())).collect();
            return Err(format!("`{}` isn't {} after the change: {}", r.name, if *on { "on" } else { "off" }, left.join(", ")));
        }
    }
    let changed: Vec<&str> = shown.iter().zip(before.iter().zip(&after)).filter(|(_, (b, a))| b != a).map(|(r, _)| r.name).collect();
    let resources: serde_json::Map<String, Value> = shown
        .iter()
        .zip(&after)
        .map(|(r, parts)| {
            let named: BTreeMap<&str, &str> = parts.iter().map(|(p, s)| (*p, s.name())).collect();
            (r.name.to_owned(), json!({"state": whole(parts).name(), "about": r.about, "parts": named}))
        })
        .collect();
    Ok(json!({"resources": resources, "changed": changed}))
}

fn on_guest(guest: &impl Guest, adb: &dyn Shell, dir: &Path, req: &Request) -> Result<Value, String> {
    let out = ask(guest, "cmd activity get-current-user")?;
    let user = sim_core::android_users::parse_current(&out).ok_or_else(|| format!("no current user in {}", out.trim()))?;
    let _one = sim_android::StateLock::take(dir, RECORD_FILE)?;
    run(&Phone { guest, adb, user }, &dir.join(RECORD_FILE), req)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = Request::parse(Platform::Android, p)?;
    let dir = d.state_dir().ok_or("this device has no AVD directory to keep what its resources were in")?;
    crate::backend::run(
        "device_resources",
        Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (
            |_: &mut ()| {
                sim_android::settings_agent::available(android)?;
                Ok((d.adb(android)?, d.adb(android)?))
            },
            |_: &mut (), (adb, agents)| {
                let agent = crate::android_ime::DeviceAgent { adb: agents, android };
                crate::android_system::run_native(&agent, |g| on_guest(g, &adb, &dir, &req))
            },
        ),
        (
            |_: &mut ()| {
                let adb = d.adb(android)?;
                adb.binary()?;
                Ok(adb)
            },
            |_: &mut (), adb| on_guest(&adb, &adb, &dir, &req),
        ),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::cell::RefCell;

    /// A guest that keeps package settings, `settings` rows and the backup switch.
    struct Fake {
        packages: RefCell<BTreeMap<&'static str, u8>>,
        settings: RefCell<BTreeMap<String, String>>,
        backup: RefCell<bool>,
        ran: RefCell<Vec<String>>,
    }

    impl Fake {
        fn new() -> Fake {
            let packages = [
                ("com.google.android.gm", 0),
                ("com.google.android.youtube", 0),
                ("com.google.android.apps.messaging", 0),
                ("com.android.vending", 0),
            ];
            Fake {
                packages: RefCell::new(packages.into()),
                settings: RefCell::default(),
                backup: RefCell::new(true),
                ran: RefCell::default(),
            }
        }
    }

    impl Shell for Fake {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.ran.borrow_mut().push(argv.join(" "));
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            let list = |keep: &dyn Fn(u8) -> bool| {
                self.packages.borrow().iter().filter(|(_, n)| keep(**n)).map(|(p, _)| format!("package:{p}\n")).collect::<String>()
            };
            let out = match argv[..] {
                ["cmd", "activity", "get-current-user"] => "0\n".to_owned(),
                ["cmd", "package", "list", "packages", "-s", ..] => list(&|_| true),
                ["cmd", "package", "list", "packages", "-d", ..] => list(&|n| n > 1),
                ["cmd", "package", "dump", p] => {
                    format!("    User 0: installed=true enabled={} instant=false\n", self.packages.borrow()[p])
                }
                ["cmd", "package", verb, "--user", "0", p] => {
                    let n = (0..=4).find(|n| res::enabled_verb(*n) == verb).unwrap();
                    *self.packages.borrow_mut().get_mut(p).unwrap() = n;
                    String::new()
                }
                ["cmd", "role", .., "android.app.role.SMS"] => "com.google.android.apps.messaging\n".to_owned(),
                ["cmd", "role", ..] => String::new(),
                ["dumpsys", ..] => "  topResumedActivity=ActivityRecord{1 u0 com.google.android.youtube/.Home t2}\n".to_owned(),
                ["bmgr", .., "enabled"] => {
                    format!("Backup Manager currently {}\n", if *self.backup.borrow() { "enabled" } else { "disabled" })
                }
                ["bmgr", .., "enable", v] => {
                    *self.backup.borrow_mut() = v == "true";
                    String::new()
                }
                _ => return Err(format!("fake guest: {argv:?}")),
            };
            Ok((out, Some(0)))
        }
    }

    /// The same phone with a settings provider.
    struct Guests<'a>(&'a Fake);

    impl Shell for Guests<'_> {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.0.run(argv)
        }
    }

    impl crate::android_settings_provider::SettingsCmd for Guests<'_> {
        fn settings(&self, argv: &[String]) -> Result<String, String> {
            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
            let at = |word: &str| argv.iter().position(|w| *w == word);
            let mut rows = self.0.settings.borrow_mut();
            if let Some(i) = at("put") {
                rows.insert(argv[i + 2].to_owned(), argv[i + 3].to_owned());
                return Ok(String::new());
            }
            if let Some(i) = at("delete") {
                return Ok(format!("Deleted {} rows\n", usize::from(rows.remove(argv[i + 2]).is_some())));
            }
            let i = at("get").unwrap();
            Ok(rows.get(argv[i + 2]).map_or("null\n".to_owned(), |v| format!("{v}\n")))
        }
    }

    fn call(fake: &Fake, dir: &Path, p: &Value) -> Result<Value, String> {
        on_guest(&Guests(fake), fake, dir, &Request::parse(Platform::Android, p)?)
    }

    #[test]
    fn resources_go_off_and_are_put_back_exactly() {
        let (fake, dir) = (Fake::new(), sim_core::scratch::Scratch::new("simee-resources"));
        fake.settings.borrow_mut().insert("window_animation_scale".into(), "0.5".into());
        let off = call(&fake, &dir, &json!({"resources": {"mail_app": false, "animations": false, "backup": false}})).unwrap();
        assert_eq!(
            off["resources"]["mail_app"],
            json!({"state": "off", "about": "the mail app and its mail links",
            "parts": {"com.google.android.gm": "off", "com.android.email": "missing"}})
        );
        assert_eq!(off["changed"], json!(["animations", "backup", "mail_app"]));
        call(&fake, &dir, &json!({"resources": {"mail_app": true}})).unwrap();
        assert_eq!(fake.packages.borrow()["com.google.android.gm"], 1);
        let back = call(&fake, &dir, &json!({"restore": true})).unwrap();
        assert_eq!(back["resources"].as_object().unwrap().len(), 3, "{back}");
        assert_eq!(fake.packages.borrow()["com.google.android.gm"], 0, "as it was, not just on");
        assert_eq!(fake.settings.borrow().get("window_animation_scale").map(String::as_str), Some("0.5"));
        assert!(!fake.settings.borrow().contains_key("animator_duration_scale"), "it had no row");
        assert!(*fake.backup.borrow() && !dir.join(RECORD_FILE).exists());
    }

    #[test]
    fn an_app_in_use_or_missing_is_refused_before_any_change() {
        let (fake, dir) = (Fake::new(), sim_core::scratch::Scratch::new("simee-resources"));
        for (name, says) in [
            ("messages_app", "is the device's sms app; it stays on"),
            ("video_app", "is the app in front"),
            ("maps_app", "this image has no `maps_app`"),
        ] {
            let e = call(&fake, &dir, &json!({"resources": {"mail_app": false, name: false}})).unwrap_err();
            assert!(e.contains(says), "{e}");
        }
        assert!(fake.packages.borrow().values().all(|n| *n == 0) && !dir.join(RECORD_FILE).exists());
        let all = call(&fake, &dir, &json!({})).unwrap();
        assert_eq!(
            (all["resources"]["store_app"]["state"].as_str(), all["resources"]["screensavers"]["state"].as_str()),
            (Some("on"), Some("on"))
        );
    }
}
