//! `ready` (#4280): whether this host can take work, for a load balancer or `GET /readyz`. It reads
//! files, the process table's last sample and the simulator service in process: no process is
//! started, and nothing changes. The judgment is [`sim_core::host_ready`]'s.

use std::path::Path;

use serde_json::{Value, json};
use sim_core::broker::pool::MemberState;
use sim_core::broker::pool_state::{Book, PoolConfig};
use sim_core::host_config::{APPLIED, Applied};
use sim_core::host_ready::{Facts, Pool};

use crate::methods::Session;

/// The pools under `state`, each with its book: `Err` names a pool whose files can't be read.
fn pools(state: &Path) -> Vec<Result<(PoolConfig, Book), String>> {
    let broker = state.join("broker");
    let mut names: Vec<String> = std::fs::read_dir(broker.join("pools"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json").map(str::to_owned))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let bad = |_: String| format!("pool `{name}`: its files can't be read");
            let text = std::fs::read_to_string(broker.join("pools").join(format!("{name}.json"))).map_err(|e| bad(e.to_string()))?;
            let config = PoolConfig::parse(&name, &text).map_err(bad)?;
            let book = match std::fs::read_to_string(broker.join("pool-members").join(format!("{name}.json"))) {
                Ok(t) => serde_json::from_str(&t).map_err(|e| bad(e.to_string()))?,
                Err(_) => Book::default(),
            };
            Ok((config, book))
        })
        .collect()
}

/// The facts from `state`, the running devices' `rows` and `holder` (who has a device's lease).
fn facts(state: Option<&Path>, rows: &[Value], holder: impl Fn(&str) -> Option<String>) -> Facts {
    let mut f = Facts::default();
    let running = |id: &str| rows.iter().any(|r| r["id"].as_str().is_some_and(|r| r.eq_ignore_ascii_case(id)));
    for pool in state.map(pools).unwrap_or_default() {
        match pool {
            Err(e) => f.problems.push(e),
            Ok((config, book)) => f.pools.push(Pool {
                name: config.pool.name,
                platform: config.platform,
                warm_min: config.pool.warm_min as usize,
                warm: book
                    .members
                    .iter()
                    .map(|r| &r.member)
                    .filter(|m| matches!(m.state, MemberState::Idle | MemberState::Assigned) && !m.lost && running(&m.id))
                    .count(),
            }),
        }
    }
    for r in rows {
        let (side, key) = match (r["platform"].as_str(), r["id"].as_str()) {
            (Some("android"), Some(id)) => (&mut f.android, id.to_owned()),
            (Some("ios"), Some(id)) => (&mut f.ios, id.to_ascii_lowercase()),
            _ => continue,
        };
        side.running += 1;
        // A pool's own lease (`pool:<name>`) is a member waiting for a session.
        side.idle += usize::from(holder(&key).is_none_or(|h| h.starts_with("pool:")));
    }
    f
}

/// Whether golden `want` is one of `android` (a golden's name or its start, `android-36_default`, or
/// its image's package or a part of it, `android-36`) or `ios` (`golden_list`'s rows: a valid one's
/// name or UDID).
fn has_golden(want: &str, android: &[(String, String)], ios: &[Value]) -> bool {
    let package = want.replace(';', "/");
    android.iter().any(|(name, p)| {
        name.strip_prefix(want).is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
            || *p == package
            || p.split('/').any(|s| s == want)
    }) || ios.iter().any(|g| g["valid"] == true && (g["name"] == want || g["udid"].as_str().is_some_and(|u| u.eq_ignore_ascii_case(want))))
}

pub(crate) fn call(s: &mut Session) -> Result<Value, String> {
    #[cfg(not(test))]
    let state = crate::state_dir();
    #[cfg(test)]
    let state = s.fake_state_dir.clone();
    let rows = crate::farm::running(s);
    let mut f = facts(state.as_deref(), &rows, crate::lease::holder);
    if let Some(farm) = crate::farm::farm(s) {
        let read = farm.ceiling().and_then(|c| Ok((c, farm.caps()?)));
        match read {
            Ok((ceiling, caps)) => (f.ceiling, f.android.cap, f.ios.cap) = (ceiling, caps.android, caps.ios),
            Err(_) => f.problems.push("the farm's ceiling can't be read".into()),
        }
    }

    let env = s.android.backend().env.clone();
    f.android.unusable = if env.sdk_root.is_none() {
        Some("no Android SDK".into())
    } else if sim_android::check_emu().is_err() {
        Some("simee's emulator, emu, isn't installed".into())
    } else {
        None
    };
    let ios = if cfg!(target_os = "macos") { crate::ios::call(&mut s.ios, "golden_list", &json!({})) } else { Ok(json!([])) };
    f.ios.unusable = if !cfg!(target_os = "macos") {
        Some("simulators need a Mac".into())
    } else {
        ios.is_err().then(|| "the simulator service doesn't answer".into())
    };

    let applied: Applied =
        state.and_then(|d| std::fs::read_to_string(d.join(APPLIED)).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if !applied.goldens.is_empty() {
        let android: Vec<_> = env.goldens().into_iter().map(|g| (g.key.name, g.key.package)).collect();
        let ios = ios.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
        f.missing_goldens = applied.goldens.into_iter().filter(|g| !has_golden(g, &android, &ios)).collect();
    }
    Ok(f.judge())
}

#[cfg(test)]
mod tests {
    use sim_core::broker::pool::Platform;

    use super::*;

    #[test]
    fn a_pool_is_warm_with_the_members_that_run_whoever_holds_them() {
        let state = sim_core::scratch::Scratch::new("ready");
        let write = |path: &str, v: Value| {
            let path = state.join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, v.to_string()).expect("write");
        };
        write("broker/pools/ci.json", json!({"platform": "android", "warm_min": 3, "candidates": ["a", "b", "c", "d"]}));
        let mut book = Book::default();
        for id in ["a", "b", "c", "d"] {
            book.add(id, Platform::Android);
        }
        for (r, st) in book.members.iter_mut().zip([MemberState::Idle, MemberState::Assigned, MemberState::Idle, MemberState::Creating]) {
            r.member.state = st;
        }
        write("broker/pool-members/ci.json", serde_json::to_value(&book).expect("book"));
        std::fs::write(state.join("broker/pools/bad.json"), "{").expect("bad");
        let row = |id: &str, platform: &str| json!({"id": id, "platform": platform});
        // `c` is in the book and no longer runs.
        let rows = [row("a", "android"), row("b", "android"), row("AB-1", "ios")];
        let f = facts(Some(&state), &rows, |id| match id {
            "a" => Some("pool:ci".into()),
            "b" => Some("session".into()),
            _ => None,
        });
        assert_eq!(f.pools, [Pool { name: "ci".into(), platform: Platform::Android, warm_min: 3, warm: 2 }]);
        assert_eq!(f.problems, ["pool `bad`: its files can't be read"], "no path in it");
        assert_eq!((f.android.running, f.android.idle, f.ios.running, f.ios.idle), (2, 1, 1, 1));
        assert_eq!(facts(None, &[], |_| None), Facts::default());
    }

    #[test]
    fn a_golden_is_named_by_its_image_or_its_simulator() {
        let android = [("android-36_default_x86_64_ab-cd".to_owned(), "system-images/android-36/default/x86_64".to_owned())];
        let ios = [json!({"name": "ios-18", "udid": "AB-1", "valid": true}), json!({"name": "ios-17", "udid": "AB-2", "valid": false})];
        for want in ["android-36", "android-36_default", "system-images;android-36;default;x86_64", "ios-18", "ab-1"] {
            assert!(has_golden(want, &android, &ios), "{want}");
        }
        for want in ["android-3", "android-35", "ios-17", ""] {
            assert!(!has_golden(want, &android, &ios), "{want}");
        }
    }
}
