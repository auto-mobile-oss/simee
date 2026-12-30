//! `lower_memory` of `boot` and `boot_many` (#4837): the host's facts for `sim_core::lower_memory`, the question instead of a start
//! when a person has to choose, and what a start took in its result.

use crate::Session;
use crate::params::opt_bool;
use serde_json::{Value, json};
use sim_core::lower_memory::{Answer, Choice, ENV, FLAG, Host, LOWER_MB, SIZE_ENV, choice, decide, question};

/// The host of a launch with `p`, whose project file may pin KVM off. What is wrong with that file is the launch's to say.
fn host(p: &Value) -> Result<Host, String> {
    let var = |name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned());
    Ok(Host {
        software: sim_android::software_mode_with(&crate::recommend::project(p).unwrap_or_default().flags),
        configured: choice(ENV, var(ENV).as_deref())?,
        size_set: var(SIZE_ENV).is_some_and(|v| !v.trim().is_empty()),
    })
}

fn asked(p: &Value) -> Result<Option<Choice>, String> {
    match p.get("lower_memory") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) => choice("lower_memory", Some(v)),
        Some(v) => Err(format!("lower_memory is {v}; use yes, no or ask")),
    }
}

/// `emu`'s flags for a launch with `p`. No question comes from here: a launch that nobody asked about takes the setting or the default.
pub(crate) fn flags(p: &Value) -> Result<&'static [&'static str], String> {
    flags_on(p, host(p)?)
}

fn flags_on(p: &Value, host: Host) -> Result<&'static [&'static str], String> {
    let lower = matches!(decide(asked(p)?, host, false), Answer::Start { lower: true, .. });
    Ok(if lower { &[FLAG, LOWER_MB] } else { &[] })
}

/// `start` with `p`, unless its `lower_memory` is `ask` and a person has to choose first: then the question, and nothing is started.
/// The result says what the devices took and why, where that changes anything or the call named it.
pub(crate) fn around(
    s: &mut Session,
    method: &str,
    p: &Value,
    start: impl FnOnce(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let host = host(p)?;
    around_on(s, method, p, host, start)
}

fn around_on(
    s: &mut Session,
    method: &str,
    p: &Value,
    host: Host,
    start: impl FnOnce(&mut Session, &Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let asked = asked(p)?;
    if asked.is_none() && !host.software {
        return start(s, p);
    }
    let (running, starting) = if host.software { devices(s, method, p)? } else { Default::default() };
    if host.software && starting.is_empty() {
        // Nothing to launch, or nothing that resolves: the method says what about it.
        return start(s, p);
    }
    let (lower, why) = match decide(asked, host, running.len() + starting.len() > 1) {
        Answer::Question => {
            let mut r = question(&running, &starting);
            if method == "boot_many" {
                // What its result always has.
                for (field, v) in [("concurrency", json!(0)), ("all_s", json!(0.0)), ("failed", json!(0)), ("unsettled", json!(0))] {
                    r[field] = v;
                }
                r["devices"] = json!([]);
            }
            return Ok(r);
        }
        Answer::Start { lower, why } => (lower, why),
    };
    // Decided once, here: the companions of a `boot` don't ask again.
    let mut p = p.clone();
    p["lower_memory"] = if host.software { json!(if lower { "yes" } else { "no" }) } else { Value::Null };
    let mut r = start(s, &p)?;
    if r.is_null() {
        r = json!({});
    }
    if let Some(fields) = r.as_object_mut() {
        fields.insert("lower_memory".into(), json!({"on": lower, "why": why}));
    }
    Ok(r)
}

/// The Android devices that run, and those the call would launch beside them.
fn devices(s: &mut Session, method: &str, p: &Value) -> Result<(Vec<String>, Vec<String>), String> {
    let asked: Vec<String> = if method == "boot_many" {
        p["devices"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_owned)).collect()
    } else {
        vec![p["device"].as_str().unwrap_or("booted").to_owned()]
    };
    let companions = method == "boot" && opt_bool(p, "companions")?.unwrap_or(false);
    let android = s.android.backend().clone();
    let running = android.listed_devices().into_iter().filter(|d| d.running.is_some()).map(|d| d.info.name).collect();
    let mut starting: Vec<String> = Vec::new();
    for d in asked.iter().filter_map(|d| android.avd_device(d).ok()) {
        let mut names = vec![(d.info.name.clone(), d.running.is_some())];
        if companions
            && let Ok((before, after)) = crate::links::companions_of(s, &(sim_core::platform::Platform::Android, d.info.udid.clone()))
        {
            let linked = before.iter().chain(&after).filter_map(|c| android.avd_device(&c.id).ok());
            names.extend(linked.map(|d| (d.info.name.clone(), d.running.is_some())));
        }
        for (name, _) in names.into_iter().filter(|(_, runs)| !runs) {
            if !starting.contains(&name) {
                starting.push(name);
            }
        }
    }
    Ok((running, starting))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::methods::tests::short_android_session;
    use sim_android::testing::fake_emulator;

    const SOFT: Host = Host { software: true, configured: None, size_set: false };
    const KVM: Host = Host { software: false, configured: None, size_set: false };

    /// Two AVDs, `one` and `two`.
    fn session(name: &str) -> (Session, sim_core::scratch::Scratch) {
        let (mut s, root) = short_android_session(name);
        for avd in ["one", "two"] {
            let p = json!({"platform": "android", "name": avd, "system_image": "system-images;android-36;google_apis;arm64-v8a"});
            crate::methods::call(&mut s, "create", &p).expect(avd);
        }
        (s, root)
    }

    /// What a start was given, or `None` when nothing was started, and the call's result.
    fn started(s: &mut Session, method: &str, p: Value, host: Host) -> (Option<Value>, Value) {
        let mut given = None;
        let r = around_on(s, method, &p, host, |_, p| {
            given = Some(p["lower_memory"].clone());
            Ok(Value::Null)
        });
        (given, r.expect("a result"))
    }

    #[test]
    fn a_second_device_is_asked_about_and_starts_as_the_answer_says() {
        let (mut s, root) = session("lm-second");
        let ask = |d: &str| json!({"device": d, "lower_memory": "ask"});
        // The first device needs no question.
        let (given, r) = started(&mut s, "boot", ask("one"), SOFT);
        assert_eq!((given, &r["lower_memory"]), (Some(json!("no")), &json!({"on": false, "why": "the default"})), "{r}");

        let _fake = fake_emulator(s.android.backend(), "one");
        let (given, r) = started(&mut s, "boot", ask("two"), SOFT);
        assert_eq!((given, r["question"]["running"].clone()), (None, json!(["one"])), "{r}");
        assert_eq!(crate::mismatch(&crate::output_schema("boot").expect("schema"), &r), None, "{r}");
        let (given, r) = started(&mut s, "boot", json!({"device": "two", "lower_memory": "yes"}), SOFT);
        assert_eq!((given, r["lower_memory"]["on"].clone()), (Some(json!("yes")), json!(true)), "{r}");
        // It runs already, so nothing would be launched.
        let (given, r) = started(&mut s, "boot", ask("one"), SOFT);
        assert_eq!((given, r), (Some(json!("ask")), Value::Null));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_caller_that_cannot_ask_is_never_held_up() {
        let (mut s, root) = session("lm-headless");
        let _fake = fake_emulator(s.android.backend(), "one");
        let (given, r) = started(&mut s, "boot", json!({"device": "two"}), SOFT);
        assert_eq!((given, r["lower_memory"]["why"].clone()), (Some(json!("no")), json!("the default")), "{r}");
        for asked in [json!({"device": "two"}), json!({"device": "two", "lower_memory": "ask"})] {
            let (given, r) = started(&mut s, "boot", asked, Host { configured: Some(Choice::Yes), ..SOFT });
            assert_eq!((given, r["lower_memory"]["why"].clone()), (Some(json!("yes")), json!(ENV)), "{r}");
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn several_devices_at_once_are_one_question() {
        let (mut s, root) = session("lm-many");
        let (given, r) = started(&mut s, "boot_many", json!({"devices": ["one", "two"], "lower_memory": "ask"}), SOFT);
        assert!(given.is_none() && r["question"]["text"].as_str().expect("text").contains("these 2 devices"), "{r}");
        assert_eq!(crate::mismatch(&crate::output_schema("boot_many").expect("schema"), &r), None, "{r}");
        let (given, _) = started(&mut s, "boot_many", json!({"devices": ["one"], "lower_memory": "ask"}), SOFT);
        assert_eq!(given, Some(json!("no")));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn with_kvm_nothing_is_asked_or_changed_and_a_choice_is_answered() {
        let (mut s, root) = session("lm-kvm");
        let _fake = fake_emulator(s.android.backend(), "one");
        assert_eq!(started(&mut s, "boot", json!({"device": "two"}), KVM), (Some(Value::Null), Value::Null));
        let (given, r) = started(&mut s, "boot", json!({"device": "two", "lower_memory": "yes"}), KVM);
        assert_eq!((given, r["lower_memory"]["on"].clone()), (Some(Value::Null), json!(false)), "{r}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// `accel = "off"` in the project file is simee's own CPU, with KVM or without (#6174).
    #[test]
    fn a_pinned_accel_off_is_a_host_without_kvm() {
        use sim_core::host_class::HostClass;
        let dir = sim_core::scratch::Scratch::new("lm-pinned");
        let file = dir.join("simee.toml");
        std::fs::write(&file, "[android.host.linux-x86_64]\naccel = \"off\"\n").expect("write");
        let soft = |p: Value| host(&p).expect("host").software;
        assert_eq!(soft(json!({})), sim_android::software_mode());
        assert_eq!(soft(json!({"project_file": file})), sim_android::software_mode() || HostClass::HOST == HostClass::LinuxX86_64);
    }

    #[test]
    fn emu_gets_the_smaller_size_only_where_it_was_chosen() {
        let lower: &[&str] = &["-code-cache-mb", "256"];
        assert_eq!(flags_on(&json!({"lower_memory": "yes"}), SOFT), Ok(lower));
        assert_eq!(flags_on(&json!({}), Host { configured: Some(Choice::Yes), ..SOFT }), Ok(lower));
        for (p, host) in [
            (json!({}), SOFT),
            (json!({"lower_memory": "ask"}), SOFT),
            (json!({"lower_memory": "no"}), Host { configured: Some(Choice::Yes), ..SOFT }),
            (json!({"lower_memory": "yes"}), KVM),
            (json!({"lower_memory": "yes"}), Host { size_set: true, ..SOFT }),
        ] {
            assert_eq!(flags_on(&p, host), Ok(&[][..]), "{p} {host:?}");
        }
        for bad in [json!("true"), json!(true), json!(256)] {
            assert!(flags_on(&json!({"lower_memory": bad}), SOFT).expect_err("refused").contains("use yes, no or ask"));
        }
    }
}
