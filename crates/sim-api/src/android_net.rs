//! Android's network methods (#416), in iOS's shapes.
//!
//! - `network_shape`, `network_state`, `network_clear`: the emulator's NAT through its console
//!   (`network speed <up>:<down>`, `network delay <ms>`, `network status`: simee's emulator and
//!   the stock one answer alike), loss as simee's `network loss <pct>` (that percent of packets
//!   dropped each way; the stock console has none, so there it is refused with the reason), and
//!   offline as airplane mode over adb. Per-host rules, source-port ranges, the proxy and
//!   injection are iOS's shaper's: refused, before anything runs, with the reason.
//! - `connections`: the guest kernel's socket tables matched to processes by socket inode
//!   (`sim_android::net`), as iOS's rows plus each socket's `uid`; `pid` is null for a socket no
//!   process could be matched to.
//! - `traffic`: bytes in and out per app uid since boot (the kernel's per-uid counters), as
//!   iOS's rows plus `uid`; `pid` is the app's own process, null when it isn't running or the uid
//!   is shared.
//!
//! - `network_mock`, `network_mocks` (#708): mock rules in that proxy, as on iOS.
//! - `network_inspect`, `network_flows` (#182): HTTPS inspection through a proxy on the host for
//!   the AVD, which the guest reaches at 10.0.2.2 through its global HTTP proxy setting, with the
//!   simee CA in its system, APEX and user stores (`sim_android::inspect`, #873). `network_flows` lists that proxy's
//!   log, so it needs inspection on: the NAT keeps only its live flows.
//!
//! `network_env` stays iOS's, and says why in its help: an Android app starts from an intent with
//! zygote's environment while the NAT shapes the whole device, so no environment shapes one app's
//! launch.

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::network::Conditions;
use sim_netshape::Profile;

use crate::params::shape_profile;

/// `network_shape` parameters only iOS shapes, and why.
const IOS_SHAPE_PARAMS: &[(&str, &str)] = &[
    ("rules", "the emulator's NAT shapes the whole device, not one host"),
    ("port_base", "a source-port range is for the iOS in-process shaper"),
    ("port_count", "a source-port range is for the iOS in-process shaper"),
    ("proxy", "the emulator's NAT shapes every flow, with no proxy"),
    ("inject", "the shaper is injected into a simulator's processes"),
];

/// Dispatches the Android network methods.
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "network_shape" => shape(android, d, p),
        "network_state" => {
            let (profile, lines, _) = current(android, d)?;
            let key = key(d);
            let port = crate::inspect::with_proxies(|m| m.get(&key).map(|px| px.port));
            let mut out =
                json!({"profile": profile, "proxy_port": port, "injected": false, "boot_injected": false, "network_status": lines});
            if let (Some(o), Value::Object(i)) = (out.as_object_mut(), inspect_state(android, d)) {
                o.extend(i);
            }
            Ok(out)
        }
        "network_flows" => crate::inspect::flows(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_replay" => crate::inspect::replay(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_har" => {
            crate::inspect::har(&key(d), &d.info.udid, p, "no inspection proxy for this device; call network_inspect {on: true}")
        }
        "network_mock" => crate::inspect::mock(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_mocks" => crate::inspect::mocks(&key(d), "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_breakpoints" => {
            crate::inspect::breakpoints(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}")
        }
        "network_paused" => crate::inspect::paused(&key(d), "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_release" => crate::inspect::release(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_inspect" => {
            if crate::params::need_bool(p, "on")? {
                inspect_on(android, d, p)
            } else {
                inspect_off(android, d)
            }
        }
        "network_clear" => {
            // Every step runs even when one fails, so a failure never leaves airplane mode on;
            // the first failure is reported afterwards.
            let mut failures: Vec<String> = Vec::new();
            // Inspection first: the guest's proxy setting and its trust of the CA go with it,
            // this process's or what a record left by one that exited says. With neither, the
            // guest's proxy isn't simee's to clear (a person's own Charles or mitmproxy at
            // 10.0.2.2:8888 stays).
            if crate::inspect::with_proxies(|m| m.contains_key(&key(d))) || crate::inspect::read_record(&key(d)).is_some() {
                failures.extend(inspect_off(android, d).err());
            }
            // Loss only where the console reports any: the stock emulator and an emu built
            // before `network loss` print no loss lines and answer the command `KO`.
            let lossy = match d.network_conditions() {
                Ok((c, _)) => c.is_lossy(),
                Err(e) => {
                    failures.push(e);
                    false
                }
            };
            failures.extend(d.set_network(Some("full"), Some("none"), None).err());
            if lossy {
                failures.extend(d.set_network(None, None, Some("none")).err());
            }
            // Only when it is on: API 29 has no `cmd connectivity airplane-mode`, and an online
            // device has nothing to undo.
            let airplane = d.adb(android).and_then(|adb| {
                if adb.airplane_mode()? {
                    adb.set_airplane_mode(false)?;
                }
                Ok(())
            });
            failures.extend(airplane.err());
            match failures.is_empty() {
                true => Ok(Value::Null),
                false => Err(format!("network_clear: {}", failures.join("; "))),
            }
        }
        "connections" => {
            let bytes = crate::params::opt_bool(p, "bytes")?.unwrap_or(false);
            let mut sockets = d.adb(android)?.sockets(bytes)?.sockets;
            // When each connection through emu's NAT started: one console command, simee's emu only.
            if bytes {
                sim_android::net::attach_opened(&mut sockets, &d.nat_flows().unwrap_or_default());
            }
            Ok(sockets.iter().map(connection).collect())
        }
        "traffic" => Ok(d
            .adb(android)?
            .traffic()?
            .into_iter()
            .map(|t| json!({"pid": t.pid, "process": t.process, "bytes_in": t.bytes_in, "bytes_out": t.bytes_out, "uid": t.uid}))
            .collect()),
        other => Err(format!("`{other}` isn't implemented for Android devices")),
    }
}

/// `network_shape`: the profile asked for over what the device has now; only what changed is
/// sent (so a latency range set from the console stays when only the speed changes).
fn shape(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    for (key, why) in IOS_SHAPE_PARAMS {
        if asks(p.get(*key)) {
            return Err(format!("`network_shape` takes `{key}` for iOS devices only ({why})"));
        }
    }
    // Checked before the device is read: what a preset or loss_pct asks for doesn't depend on it,
    // and whether the device can lose packets is in its advertisement.
    if shape_profile(p, Profile::default())?.loss_pct > 0 {
        d.check_network_loss().map_err(|why| {
            format!("`network_shape` takes `loss_pct` (and so the lossy and very-bad presets) on simee's emu only: {why}")
        })?;
    }
    let (base, _, base_lossy) = current(android, d)?;
    let want = shape_profile(p, base.clone())?;
    let speed = ((want.up_kbps, want.down_kbps) != (base.up_kbps, base.down_kbps)).then(|| match (want.up_kbps, want.down_kbps) {
        (0, 0) => "full".to_owned(),
        (up, down) => format!("{up}:{down}"),
    });
    let delay = (want.latency_ms != base.latency_ms).then(|| match want.latency_ms {
        0 => "none".to_owned(),
        ms => ms.to_string(),
    });
    // A loss under 0.5% reads back as 0, so what the device has is judged by its own report.
    let loss = (want.loss_pct != base.loss_pct || (want.loss_pct == 0 && base_lossy)).then(|| match want.loss_pct {
        0 => "none".to_owned(),
        pct => pct.to_string(),
    });
    let mut commands = d.set_network(speed.as_deref(), delay.as_deref(), loss.as_deref())?;
    if want.offline != base.offline {
        commands.extend(d.adb(android)?.set_airplane_mode(want.offline)?);
    }
    Ok(json!({"profile": want, "proxy_port": null, "injected": false, "inject_mode": "none", "commands": commands}))
}

/// The key of an AVD's inspection proxy among the shaping proxies.
fn key(d: &Device) -> String {
    format!("android:{}", d.info.udid)
}

/// Where the guest reaches the host's loopback (simee's emu and the stock emulator alike).
const HOST_ALIAS: &str = "10.0.2.2";

/// `network_inspect {on: true}` on Android: a proxy for the AVD on the host's loopback (with an
/// empty profile: the emulator's NAT still shapes), an inspector on it, the simee CA in the
/// stores the guest's API level has (`sim_android::inspect`; without root refused, or with
/// `trust: "manual"` left for the person to install), then the guest's global HTTP proxy pointed
/// at it. The device's record, naming the files inspection writes, is written before the guest
/// changes; anything that fails undoes what came before.
fn inspect_on(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let limit = crate::inspect::body_limit(p)?;
    #[cfg(not(feature = "inspect"))]
    {
        let _ = (android, d, limit);
        Err(crate::inspect::unavailable())
    }
    #[cfg(feature = "inspect")]
    {
        let adb = d.adb(android)?;
        let boot = adb.boot_id()?;
        let ca = crate::inspect::ca()?;
        // What the guest is given, and the names it is recorded (and later removed) by, come
        // from the same text.
        let pem = ca.pem();
        let sha = sim_netshape::inspect::pem_sha256(pem).ok_or("the simee CA's certificate can't be read")?;
        let manual = match crate::params::str_param(p, "trust") {
            None => false,
            Some("manual") => true,
            Some(other) => return Err(format!("`trust` takes \"manual\" (on an image without root), not `{other}`")),
        };
        // Which stores, and which files in them, before anything changes: refused here without
        // root unless manual.
        let trust = adb.plan_inspection_ca(pem, manual)?;
        let key = key(d);
        let path = sim_netshape::write_profile(&format!("android-{}", d.info.udid), &Profile::default())?;
        let port = crate::inspect::with_proxies(|m| -> Result<u16, String> {
            if let Some(px) = m.get(&key) {
                return Ok(px.port);
            }
            let px = sim_netshape::proxy::Proxy::start(path).map_err(|e| e.to_string())?;
            px.set_observer(Some(crate::record::network::tap(&d.info.udid)));
            let port = px.port;
            m.insert(key.clone(), px);
            Ok(port)
        })?;
        crate::inspect::set_owned(&key, true);
        let guest = format!("{HOST_ALIAS}:{port}");
        // What an earlier process left recorded stays recorded if this fails.
        let prior = crate::inspect::read_record(&key);
        let mut rec = crate::inspect::Record::begin(&key, "android", &d.info.udid);
        rec.add_sha(&sha);
        // System-store files an earlier boot's inspection wrote went with its tmpfs: they stay
        // recorded only for the boot that wrote them.
        if rec.android_boot != boot {
            rec.android_names.clear();
            rec.android_boot = boot.clone();
        }
        if let Some(n) = &trust.system {
            rec.add_android_name(n);
        }
        if let Some(n) = &trust.user {
            rec.add_android_user_name(n);
        }
        rec.android_manual |= manual && trust.plan == sim_core::ca_trust::AndroidPlan::Manual;
        rec.trust_note = trust.plan.note();
        rec.proxy_port = Some(port);
        rec.guest_proxy = Some(guest.clone());
        let undo = |trusted: bool| {
            if trusted {
                let (system, user): (Vec<String>, Vec<String>) =
                    (trust.system.iter().cloned().collect(), trust.user.iter().cloned().collect());
                let _ = adb.distrust_inspection_ca(&system, &user, std::slice::from_ref(&sha), &boot, rec.android_manual);
            }
            crate::inspect::with_proxies(|m| m.remove(&key));
            crate::inspect::set_owned(&key, false);
            crate::inspect::restore_record(&key, prior.as_ref());
        };
        crate::inspect::start(&key, ca.clone(), limit)?;
        // Written before the guest changes, so a crash from here on leaves a record to undo.
        if let Err(e) = crate::inspect::write_record(&key, &rec) {
            undo(false);
            return Err(e);
        }
        if let Err(e) = adb.trust_inspection_ca(&trust, pem) {
            // A partial install (a mount, then a failure) is undone as well.
            undo(true);
            return Err(e);
        }
        if let Err(e) = adb.set_http_proxy(Some((HOST_ALIAS, port))) {
            let _ = adb.set_http_proxy(None);
            undo(true);
            return Err(e);
        }
        let mut out = json!({"inspecting": true, "proxy_port": port, "guest_proxy": guest,
            "ca": crate::inspect::ca_info(&ca), "trust": trust.plan.summary(), "body_limit": limit});
        if let Some(note) = &rec.trust_note {
            out["trust_note"] = note.clone().into();
        }
        Ok(out)
    }
}

/// `network_inspect {on: false}` on Android: the guest's proxy setting cleared, the store files
/// its record says inspection wrote out of its stores while they still hold a simee CA (so a CA
/// `cert_install` or a person put there stays), the APEX bind mounts gone from every app's
/// namespace once simee added nothing else, the proxy stopped. After the manual path the
/// certificate left in Download goes, and the answer says a CA the person installed stays. The record makes this work from any process:
/// after one that inspected exited, the guest still trusted its CA and pointed at its dead proxy.
/// Every step runs; the first failure is reported after, and the record stays until all of it
/// is undone.
fn inspect_off(android: &Android, d: &Device) -> Result<Value, String> {
    let key = key(d);
    let live_port = crate::inspect::with_proxies(|m| m.get(&key).map(|px| px.port));
    let was = crate::inspect::stop(&key);
    let rec = crate::inspect::read_record(&key);
    let adb = d.adb(android)?;
    let mut failures: Vec<String> = Vec::new();
    // Only a proxy simee set: the one this process points the guest at, or the one the record
    // says an earlier process did. A guest proxy that is anything else is the person's.
    let owned = live_port.map(|p| format!("{HOST_ALIAS}:{p}")).or_else(|| rec.as_ref().and_then(|r| r.guest_proxy.clone()));
    let cleared = match (adb.http_proxy(), owned) {
        (Ok(Some(now)), Some(mine)) if now == mine => match adb.set_http_proxy(None) {
            Ok(()) => true,
            Err(e) => {
                failures.push(e);
                false
            }
        },
        (Err(e), Some(_)) => {
            failures.push(e);
            false
        }
        _ => false,
    };
    let (system, user, manual, boot) = rec
        .as_ref()
        .map(|r| (r.android_names.clone(), r.android_user_names.clone(), r.android_manual, r.android_boot.clone()))
        .unwrap_or_default();
    let shas = crate::inspect::known_shas(rec.as_ref());
    let removed = match adb.distrust_inspection_ca(&system, &user, &shas, &boot, manual) {
        Ok(removed) => removed,
        Err(e) => {
            failures.push(e);
            false
        }
    };
    crate::inspect::with_proxies(|m| m.remove(&key));
    crate::inspect::set_owned(&key, false);
    // On a failure the record stays as it was: removing is safe to run again.
    if failures.is_empty() {
        crate::inspect::remove_record(&key);
    }
    match failures.first() {
        None => {
            let mut out = json!({"inspecting": false, "was_inspecting": was, "ca_removed": removed, "proxy_cleared": cleared,
                "recovered": rec.is_some() && !was});
            if manual {
                out["note"] = sim_core::ca_trust::manual_off_note().into();
            }
            Ok(out)
        }
        Some(_) => Err(format!("network_inspect off: {}", failures.join("; "))),
    }
}

/// `network_state`'s inspection fields on Android: what [`crate::inspect::state_json`] says, and
/// for a `stale` record (a simee that exited left the device inspected) the guest's proxy as it
/// is now and whether the guest still trusts a CA file inspection wrote, in the system store or
/// the user store (which a reboot doesn't clear). A guest proxy no record names isn't simee's,
/// so it isn't reported as stale.
fn inspect_state(android: &Android, d: &Device) -> Value {
    let key = key(d);
    let mut v = crate::inspect::state_json(&key);
    if v["inspecting"] == true || v.get("inspected_by").is_some() || v.get("stale").is_none() {
        return v;
    }
    let Ok(adb) = d.adb(android) else { return v };
    let rec = crate::inspect::read_record(&key);
    let current = adb.http_proxy().ok().flatten();
    // Reported when it is the one the record says simee set.
    v["stale"]["guest_proxy"] = current.filter(|c| rec.as_ref().and_then(|r| r.guest_proxy.as_ref()) == Some(c)).into();
    let shas = crate::inspect::known_shas(rec.as_ref());
    let (system, user) = rec.map(|r| (r.android_names, r.android_user_names)).unwrap_or_default();
    v["stale"]["trusted"] = adb.trusts_inspection_ca(&system, &user, &shas).unwrap_or(false).into();
    v
}

/// Whether a parameter asks for something: not absent, `null`, `false`, `0` or empty.
fn asks(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        Some(Value::Bool(true)) => true,
    }
}

/// The device's shaping as a profile: the console's conditions (a latency range, and a loss
/// that differs each way, read as their mean) and airplane mode as offline; with the console's
/// report, and whether any packets are lost (the profile's whole percent can read 0 for a smaller loss).
fn current(android: &Android, d: &Device) -> Result<(Profile, Vec<String>, bool), String> {
    let (c, lines) = d.network_conditions()?;
    let offline = d.adb(android)?.airplane_mode()?;
    Ok((profile_of(&c, offline), lines, c.is_lossy()))
}

fn profile_of(c: &Conditions, offline: bool) -> Profile {
    let kbps = |bps: f64| (bps / 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
    let latency = (i64::from(c.min_latency_ms.max(0)) + i64::from(c.max_latency_ms.max(0))) / 2;
    Profile {
        offline,
        latency_ms: u32::try_from(latency).unwrap_or(u32::MAX),
        down_kbps: kbps(c.download_bps),
        up_kbps: kbps(c.upload_bps),
        loss_pct: ((c.upload_loss_pct + c.download_loss_pct) / 2.0).round().clamp(0.0, 100.0) as u32,
        ..Profile::default()
    }
}

/// A socket as iOS's `connections` row (`lsof`'s names and endpoints), with its `uid`.
fn connection(s: &sim_android::net::Socket) -> Value {
    let row = sim_debug::net::Connection::from_socket(&sim_debug::net::Socket {
        pid: s.pid.unwrap_or_default(),
        process: s.process.clone(),
        fd: s.fd.unwrap_or_default(),
        protocol: s.protocol,
        local: s.local,
        remote: s.remote,
        tcp_state: s.tcp_state,
        bytes_in: s.bytes_in,
        bytes_out: s.bytes_out,
        opened: s.opened,
    });
    let mut out = json!({"pid": s.pid, "process": row.process, "protocol": row.protocol, "local": row.local, "remote": row.remote,
        "state": row.state, "uid": s.uid});
    for (key, value) in [("bytes_in", row.bytes_in), ("bytes_out", row.bytes_out), ("opened", row.opened)] {
        if let Some(n) = value {
            out[key] = json!(n);
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::{Value, json};
    use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator, fake_old_emulator, fake_stock_emulator};

    use crate::methods::{Session, call};

    /// The methods Android has, and the ones that stay iOS's (each says why in its help).
    const SHARED: &[&str] = &[
        "network_shape",
        "network_state",
        "network_clear",
        "network_flows",
        "network_mock",
        "network_mocks",
        "network_breakpoints",
        "network_paused",
        "network_release",
        "network_inspect",
        "connections",
        "traffic",
    ];
    const IOS_ONLY: &[&str] = &["network_env"];

    /// HTTPS inspection on an AVD (#182): the proxy starts on the host, the CA goes in the guest's
    /// system store, its global proxy points at 10.0.2.2, and off undoes each. (Its own AVD
    /// name: the proxies are the process's, and other tests clear `phone`'s.)
    #[cfg(feature = "inspect")]
    #[test]
    fn network_inspect_trusts_the_ca_points_the_guest_and_off_undoes_both() {
        let (mut s, root, adb, _emulator) = session_named("inspect", Emu::Simee, "inspected");
        let run = |s: &mut Session, method: &str, p: Value| run_on(s, "inspected", method, p);
        assert_eq!(
            run(&mut s, "network_flows", json!({})),
            Err("no inspection proxy for this device; call network_inspect {on: true}".into()),
            "no proxy before inspection"
        );
        let on = run(&mut s, "network_inspect", json!({"on": true, "body_limit": 4096})).expect("on");
        let port = on["proxy_port"].as_u64().expect("port");
        assert_eq!(on["guest_proxy"], json!(format!("10.0.2.2:{port}")));
        assert_eq!((on["inspecting"].clone(), on["body_limit"].clone()), (json!(true), json!(4096)));
        assert!(on["ca"]["subject"].as_str().is_some_and(|s| s.starts_with("simee inspection CA ")), "{on}");
        assert!(on["ca"].get("key").is_none() && !on.to_string().contains("PRIVATE KEY"), "never the key");
        assert!(on["trust"].as_str().is_some_and(|t| t.contains("user store")) && on.get("trust_note").is_none(), "{on}");
        assert!(adb.ca_trusted());
        assert_eq!(adb.ca_names("ca.user").len(), 1, "Chrome's store too (#873)");
        assert_eq!(adb.http_proxy(), Some(format!("10.0.2.2:{port}")));
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!((state["inspecting"].clone(), state["proxy_port"].clone()), (json!(true), json!(port)));
        assert!(state.get("trust_note").is_none(), "{state}");
        assert_eq!(run(&mut s, "network_flows", json!({})), Ok(json!([])));
        // Mock rules (#708) go to the inspection proxy, and are listed while it runs.
        let set = run(&mut s, "network_mock", json!({"rules": [{"id": "m", "respond": {"status": 503}}]})).expect("mock");
        assert_eq!((set["rules"].clone(), set["inspecting"].clone()), (json!(1), json!(true)));
        assert_eq!(run(&mut s, "network_mocks", json!({})).expect("mocks")["rules"][0]["id"], "m");
        // Breakpoints (#709) too, and they go with inspection.
        let bp = run(&mut s, "network_breakpoints", json!({"rules": [{"id": "b", "on": "response"}]})).expect("breakpoints");
        assert_eq!((bp["rules"].clone(), bp["inspecting"].clone()), (json!(1), json!(true)));
        let held = run(&mut s, "network_paused", json!({})).expect("paused");
        assert_eq!((held["paused"].clone(), held["breakpoints"][0]["id"].clone()), (json!([]), json!("b")));
        assert!(run(&mut s, "network_release", json!({"id": "p9"})).expect_err("none").contains("nothing is held"));
        let off = run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!(
            (off["inspecting"].clone(), off["was_inspecting"].clone(), off["ca_removed"].clone()),
            (json!(false), json!(true), json!(true))
        );
        assert!(!adb.ca_trusted() && adb.http_proxy().is_none() && adb.ca_names("ca.user").is_empty());
        assert!(run(&mut s, "network_flows", json!({})).is_err(), "the proxy stopped");
        assert!(run(&mut s, "network_mocks", json!({})).is_err(), "its rules went with it");
        assert!(run(&mut s, "network_paused", json!({})).is_err(), "and so did its breakpoints");
        // network_clear ends inspection too.
        run(&mut s, "network_inspect", json!({"on": true})).expect("on again");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(!adb.ca_trusted() && adb.http_proxy().is_none());
        std::fs::remove_dir_all(root).ok();
    }

    /// An image without `su` (google_play) can't take a CA in any store: by default inspection is
    /// refused with what to do and nothing changes; `trust: "manual"` leaves the certificate for
    /// the person to install, says how while on, and off says the installed CA stays (#873).
    #[cfg(feature = "inspect")]
    #[test]
    fn network_inspect_on_an_image_without_root_is_refused_unless_manual() {
        let (mut s, root, adb, _emulator) = session_named("inspect-noroot", Emu::Simee, "unrooted");
        let run = |s: &mut Session, method: &str, p: Value| run_on(s, "unrooted", method, p);
        adb.no_root();
        let err = run(&mut s, "network_inspect", json!({"on": true})).expect_err("no su");
        assert!(err.contains("google_apis") && err.contains("trust: \"manual\""), "{err}");
        assert!(adb.http_proxy().is_none() && !adb.ca_trusted() && !adb.ca_offered());
        assert!(run(&mut s, "network_flows", json!({})).is_err(), "no proxy left running");
        assert!(run(&mut s, "network_inspect", json!({"body_limit": 1})).is_err(), "`on` is required");
        assert!(run(&mut s, "network_inspect", json!({"on": true, "trust": "auto"})).expect_err("unknown").contains("manual"));
        // The manual path.
        let on = run(&mut s, "network_inspect", json!({"on": true, "trust": "manual"})).expect("on, manual");
        assert!(on["trust"].as_str().is_some_and(|t| t.starts_with("manual")), "{on}");
        let note = on["trust_note"].as_str().expect("a note");
        assert!(note.contains("/sdcard/Download/simee-inspection-ca.crt") && note.contains("CA certificate"), "{note}");
        assert!(adb.ca_offered() && !adb.ca_trusted() && adb.http_proxy().is_some());
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!(state["trust_note"].as_str(), Some(note), "{state}");
        let off = run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!(off["ca_removed"], json!(false), "{off}");
        assert!(off["note"].as_str().is_some_and(|n| n.contains("stays trusted until you remove it")), "{off}");
        assert!(!adb.ca_offered() && adb.http_proxy().is_none());
        std::fs::remove_dir_all(root).ok();
    }

    /// `trust: "manual"` on an image with a root shell is refused, and nothing changes (#873).
    #[cfg(feature = "inspect")]
    #[test]
    fn network_inspect_manual_trust_is_refused_on_a_root_image() {
        let (mut s, root, adb, _emulator) = session_named("inspect-manual-root", Emu::Simee, "rooted");
        let err = run_on(&mut s, "rooted", "network_inspect", json!({"on": true, "trust": "manual"})).expect_err("refused");
        assert!(err.contains("has a root shell") && err.contains("omit trust"), "{err}");
        assert!(adb.http_proxy().is_none() && !adb.ca_trusted() && !adb.ca_offered());
        std::fs::remove_dir_all(root).ok();
    }

    /// A CA `cert_install` put on the device (the simee CA itself, in both stores) is the
    /// person's: inspection on finds it there and writes nothing, and inspection off leaves it.
    #[cfg(feature = "inspect")]
    #[test]
    fn inspection_off_leaves_a_ca_cert_install_put_there() {
        let (mut s, root, adb, _emulator) = session_named("inspect-certinstall", Emu::Simee, "certinstalled");
        let run = |s: &mut Session, method: &str, p: Value| run_on(s, "certinstalled", method, p);
        let ca = crate::inspect::ca().expect("ca");
        for scope in ["system", "user"] {
            let out = run(&mut s, "cert_install", json!({"pem": ca.pem(), "scope": scope})).expect("cert_install");
            assert_eq!(out["already"], json!(false), "{out}");
        }
        let (system, user) = (adb.ca_names("ca.ovl"), adb.ca_names("ca.user"));
        assert_eq!(user.len(), 1);
        run(&mut s, "network_inspect", json!({"on": true})).expect("on");
        let rec = crate::inspect::read_record("android:certinstalled").expect("record");
        assert!(rec.android_names.is_empty() && rec.android_user_names.is_empty(), "nothing is inspection's: {rec:?}");
        let off = run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!(off["ca_removed"], json!(false), "{off}");
        assert_eq!((adb.ca_names("ca.ovl"), adb.ca_names("ca.user")), (system, user), "both installed CAs stay");
        let listed = run(&mut s, "certs", json!({})).expect("certs");
        let sha = ca.sha256();
        let ours: Vec<&Value> = listed["certs"].as_array().expect("certs").iter().filter(|c| c["sha256"] == json!(sha)).collect();
        assert!(!ours.is_empty(), "still listed: {listed}");
        // The other order: inspection writes it, then cert_install finds it and takes it over.
        run(&mut s, "cert_remove", json!({"fingerprint": sha})).expect("remove");
        run(&mut s, "network_inspect", json!({"on": true})).expect("on");
        assert_eq!(adb.ca_names("ca.user").len(), 1);
        let out = run(&mut s, "cert_install", json!({"pem": ca.pem(), "scope": "user"})).expect("cert_install");
        assert_eq!(out["already"], json!(true), "{out}");
        run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!(adb.ca_names("ca.user").len(), 1, "cert_install's now");
        assert!(adb.ca_names("ca.ovl").is_empty(), "the system copy was inspection's");
        // cert_remove takes both files, the record still names them, and cert_install puts the
        // CA back under the same names: it is the person's, and off leaves it. Both stores start
        // empty, so inspection writes (and records) a name in each, the user store's too.
        run(&mut s, "cert_remove", json!({"fingerprint": sha})).expect("clear");
        assert!(adb.ca_names("ca.user").is_empty() && adb.ca_names("ca.ovl").is_empty());
        run(&mut s, "network_inspect", json!({"on": true})).expect("on");
        let rec = crate::inspect::read_record("android:certinstalled").expect("record");
        assert_eq!((rec.android_names.len(), rec.android_user_names.len()), (1, 1), "{rec:?}");
        run(&mut s, "cert_remove", json!({"fingerprint": sha})).expect("remove");
        for scope in ["system", "user"] {
            let out = run(&mut s, "cert_install", json!({"pem": ca.pem(), "scope": scope})).expect("cert_install");
            assert_eq!(out["already"], json!(false), "{out}");
        }
        run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!(adb.ca_names("ca.user").len(), 1, "the reinstalled user CA stays");
        assert_eq!(adb.ca_names("ca.ovl").len(), 1, "and the system one");
        std::fs::remove_dir_all(root).ok();
    }

    /// After the process that inspected dies (its proxy gone with it, nothing undone), another
    /// process sees the leftover in `network_state` and `network_clear` undoes it from the
    /// record: the CA leaves the guest's store and its proxy setting goes.
    #[cfg(feature = "inspect")]
    #[test]
    fn a_crashed_inspection_is_seen_and_cleaned_up_from_its_record() {
        let (mut s, root, adb, _emulator) = session_named("inspect-crash", Emu::Simee, "crashed");
        let run = |s: &mut Session, method: &str, p: Value| run_on(s, "crashed", method, p);
        let on = run(&mut s, "network_inspect", json!({"on": true})).expect("on");
        let port = on["proxy_port"].as_u64().expect("port");
        let key = "android:crashed";
        let rec = crate::inspect::read_record(key).expect("a record before the guest changed");
        assert_eq!(rec.android_names.len(), 1);
        assert_eq!(rec.ca_sha256, [on["ca"]["sha256"].as_str().expect("sha").to_owned()], "the fingerprint of what was installed");
        assert_eq!(rec.guest_proxy, Some(format!("10.0.2.2:{port}")));
        // The crash: this process's proxy vanishes with nothing undone, and the record names a
        // process that has exited.
        crate::inspect::with_proxies(|m| m.remove(key));
        crate::inspect::set_owned(key, false);
        let mut child = std::process::Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().expect("child");
        let gone = child.id();
        child.wait().expect("wait");
        crate::inspect::write_record(key, &crate::inspect::Record { pid: gone, ..rec }).expect("record");
        assert!(adb.ca_trusted() && adb.http_proxy().is_some(), "the guest is left as it was");
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!(state["inspecting"], json!(false));
        assert_eq!((state["stale"]["pid"].clone(), state["stale"]["trusted"].clone()), (json!(gone), json!(true)), "{state}");
        assert_eq!(state["stale"]["guest_proxy"], json!(format!("10.0.2.2:{port}")));
        // A guest reboot drops the system store's tmpfs, not the user-store file Chrome reads.
        adb.drop_ca_tmpfs();
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!(state["stale"]["trusted"], json!(true), "the user store still trusts it: {state}");
        // A new process's network_clear (this one holds no proxy for it) cleans up.
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(!adb.ca_trusted() && adb.http_proxy().is_none() && adb.ca_names("ca.user").is_empty());
        assert!(crate::inspect::read_record(key).is_none(), "the record goes once all of it is undone");
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert!(state.get("stale").is_none(), "{state}");
        std::fs::remove_dir_all(root).ok();
    }

    /// A guest proxy simee didn't set (a person's Charles or mitmproxy at 10.0.2.2:8888) is left
    /// alone by `network_clear` and `network_inspect {on: false}`, and isn't reported stale; one a
    /// record names is cleared only while it still reads as recorded.
    #[cfg(feature = "inspect")]
    #[test]
    fn only_a_proxy_simee_set_is_cleared() {
        let (mut s, root, adb, _emulator) = session_named("inspect-foreign", Emu::Simee, "foreignproxy");
        let run = |s: &mut Session, method: &str, p: Value| run_on(s, "foreignproxy", method, p);
        let d = s.android.backend().device("foreignproxy").expect("device");
        let a = d.adb(s.android.backend()).expect("adb");
        a.set_http_proxy(Some(("10.0.2.2", 8888))).expect("proxy");
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert!(state.get("stale").is_none(), "{state}");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert_eq!(adb.http_proxy().as_deref(), Some("10.0.2.2:8888"), "no record: not simee's");
        let off = run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!(off["proxy_cleared"], json!(false));
        assert_eq!(adb.http_proxy().as_deref(), Some("10.0.2.2:8888"));
        // A record that names another port: the person changed it since, so it stays.
        let key = "android:foreignproxy";
        let rec = crate::inspect::Record {
            platform: "android".into(),
            device: "foreignproxy".into(),
            pid: 1,
            guest_proxy: Some("10.0.2.2:49999".into()),
            ..Default::default()
        };
        crate::inspect::write_record(key, &rec).expect("record");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert_eq!(adb.http_proxy().as_deref(), Some("10.0.2.2:8888"), "the record's proxy isn't the current one");
        // The recorded proxy is cleared.
        a.set_http_proxy(Some(("10.0.2.2", 49999))).expect("proxy");
        crate::inspect::write_record(key, &rec).expect("record");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(adb.http_proxy().is_none());
        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(not(feature = "inspect"))]
    #[test]
    fn network_inspect_says_this_build_has_none() {
        let (mut s, root, adb, _emulator) = session("inspect-off");
        let err = run(&mut s, "network_inspect", json!({"on": true})).expect_err("unavailable");
        assert!(err.contains("--features inspect"), "{err}");
        assert!(adb.calls().is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    fn session(tag: &str) -> (Session, std::path::PathBuf, FakeAdb, FakeEmulator) {
        session_as(tag, Emu::Simee)
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Emu {
        Simee,
        Stock,
        /// simee's emu built before `network loss`.
        Old,
    }

    /// A session whose device runs under simee's emu, the stock emulator or an older simee emu.
    fn session_as(tag: &str, emu: Emu) -> (Session, std::path::PathBuf, FakeAdb, FakeEmulator) {
        session_named(tag, emu, "phone")
    }

    /// A session whose AVD is `name`: the proxies are the process's, keyed by AVD name, so tests
    /// that inspect use a name no other test clears.
    fn session_named(tag: &str, emu: Emu, name: &str) -> (Session, std::path::PathBuf, FakeAdb, FakeEmulator) {
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-net-{tag}-{}", std::process::id()));
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create(name, "system-images;android-36;google_apis;x86_64", None).expect("create");
        let adb = fake_adb(&android);
        let emulator = match emu {
            Emu::Stock => fake_stock_emulator(&android, name),
            Emu::Old => fake_old_emulator(&android, name),
            Emu::Simee => fake_emulator(&android, name),
        };
        (Session::with_android(android), root, adb, emulator)
    }

    fn run(s: &mut Session, method: &str, p: Value) -> Result<Value, String> {
        run_on(s, "phone", method, p)
    }

    fn run_on(s: &mut Session, device: &str, method: &str, p: Value) -> Result<Value, String> {
        let mut p = p;
        p["device"] = json!(device);
        p["platform"] = json!("android");
        call(s, method, &p)
    }

    fn shaping(emulator: &FakeEmulator) -> Vec<String> {
        emulator.console.lock().expect("console").iter().filter(|c| c.starts_with("network ") && *c != "network status").cloned().collect()
    }

    fn profile(name: &str) -> Value {
        serde_json::to_value(sim_netshape::Profile::preset(name).expect("preset")).expect("json")
    }

    #[test]
    fn help_lists_the_platforms_and_the_ios_only_ones_say_why() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        let row = |m: &str| help.as_array().and_then(|a| a.iter().find(|x| x["method"] == m)).cloned().expect(m);
        for method in SHARED {
            assert_eq!(row(method)["platforms"], json!(["android", "ios"]), "{method}");
        }
        for method in IOS_ONLY {
            let r = row(method);
            assert_eq!(r["platforms"], json!(["ios"]), "{method}");
            assert!(r["doc"].as_str().is_some_and(|d| d.contains("not on Android: ")), "{method} says why: {r}");
        }
    }

    #[test]
    fn the_ios_only_ones_fail_on_android_naming_ios() {
        let (mut s, root, adb, emulator) = session("iosonly");
        for method in IOS_ONLY {
            assert_eq!(run(&mut s, method, json!({})), Err(format!("`{method}` isn't available on Android devices (it works on iOS)")));
        }
        assert!(adb.calls().is_empty() && shaping(&emulator).is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn network_shape_sets_the_consoles_speed_and_delay_from_a_preset() {
        let (mut s, root, adb, emulator) = session("preset");
        let out = run(&mut s, "network_shape", json!({"preset": "3g"})).expect("shape");
        assert_eq!(
            out,
            json!({"profile": profile("3g"), "proxy_port": null, "injected": false, "inject_mode": "none",
                "commands": ["network speed 330:780", "network delay 200"]})
        );
        // A field alone changes only what it names: the rest is read back from the device.
        let out = run(&mut s, "network_shape", json!({"latency_ms": 50, "proxy": false, "inject": false, "rules": []})).expect("latency");
        assert_eq!(out["commands"], json!(["network delay 50"]));
        assert_eq!(
            (&out["profile"]["down_kbps"], &out["profile"]["up_kbps"], &out["profile"]["latency_ms"]),
            (&json!(780), &json!(330), &json!(50))
        );
        assert_eq!(shaping(&emulator), ["network speed 330:780", "network delay 200", "network delay 50"]);
        assert!(!adb.calls().iter().any(|c| c.contains("airplane-mode")), "online throughout: {:?}", adb.calls());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn offline_is_airplane_mode_and_state_reads_it_back() {
        let (mut s, root, adb, emulator) = session("offline");
        let out = run(&mut s, "network_shape", json!({"preset": "offline"})).expect("offline");
        assert_eq!(out["profile"], profile("offline"));
        assert_eq!(out["commands"], json!(["cmd connectivity airplane-mode enable"]), "unshaped speed and delay stay as they are");
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!(state["profile"], profile("offline"));
        assert_eq!((&state["proxy_port"], &state["injected"], &state["boot_injected"]), (&Value::Null, &json!(false), &json!(false)));
        assert_eq!(state["network_status"][0], "Current network status:");
        let out = run(&mut s, "network_shape", json!({"preset": "edge"})).expect("edge");
        assert_eq!(out["commands"], json!(["network speed 200:240", "network delay 400", "cmd connectivity airplane-mode disable"]));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("edge"));
        assert!(adb.calls().contains(&"shell cmd connectivity airplane-mode enable".to_owned()));
        assert_eq!(shaping(&emulator), ["network speed 200:240", "network delay 400"]);
        std::fs::remove_dir_all(root).ok();
    }

    /// Makes the fake guest an older Android.
    fn api(root: &std::path::Path, level: u32) {
        std::fs::write(root.join("sdk/platform-tools/sdk"), format!("{level}\n")).expect("sdk");
    }

    #[test]
    fn api_29_has_no_airplane_mode_command_so_offline_and_clear_use_the_setting() {
        let (mut s, root, adb, _emulator) = session("api29");
        api(&root, 29);
        let out = run(&mut s, "network_shape", json!({"preset": "offline"})).expect("offline");
        assert_eq!(
            out["commands"],
            json!(["settings put global airplane_mode_on 1", "am broadcast -a android.intent.action.AIRPLANE_MODE --ez state true"])
        );
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("offline"));
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("none"));
        // Online already: clear touches nothing.
        let before = adb.calls().len();
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(!adb.calls()[before..].iter().any(|c| c.contains("airplane_mode_on 0") || c.contains("am broadcast")), "{:?}", adb.calls());
        assert!(!adb.calls().iter().any(|c| c.contains("cmd connectivity")), "{:?}", adb.calls());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn api_30_and_later_use_the_connectivity_command() {
        let (mut s, root, adb, _emulator) = session("api30");
        api(&root, 30);
        let out = run(&mut s, "network_shape", json!({"preset": "offline"})).expect("offline");
        assert_eq!(out["commands"], json!(["cmd connectivity airplane-mode enable"]));
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(adb.calls().contains(&"shell cmd connectivity airplane-mode disable".to_owned()), "{:?}", adb.calls());
        assert!(!adb.calls().iter().any(|c| c.contains("am broadcast")), "{:?}", adb.calls());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn network_clear_removes_every_condition() {
        let (mut s, root, adb, emulator) = session("clear");
        run(&mut s, "network_shape", json!({"preset": "lte", "offline": true})).expect("shape");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert_eq!(&shaping(&emulator)[2..], ["network speed full", "network delay none"], "no loss to clear, so none is sent");
        assert_eq!(adb.calls().last().map(String::as_str), Some("shell cmd connectivity airplane-mode disable"));
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!(state["profile"], profile("none"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn network_shape_refuses_what_only_ios_shapes_before_anything_runs() {
        let (mut s, root, adb, emulator) = session("refuse");
        for (p, says) in [
            (json!({"rules": [{"pattern": "*", "offline": true}]}), "`rules`"),
            (json!({"port_base": 40000}), "`port_base`"),
            (json!({"port_count": 10}), "`port_count`"),
            (json!({"proxy": true}), "`proxy`"),
            (json!({"inject": "boot"}), "`inject`"),
        ] {
            let err = run(&mut s, "network_shape", p.clone()).expect_err("refused");
            assert!(err.contains(says) && err.contains("iOS"), "{p}: {err}");
        }
        assert_eq!(run(&mut s, "network_shape", json!({"preset": "warp"})), Err("unknown preset `warp`".into()));
        assert!(adb.calls().is_empty(), "{:?}", adb.calls());
        assert!(emulator.console.lock().expect("console").is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    /// iOS's loss presets (lossy: 100 ms, 2000/1000 kbit/s, 10%; very-bad: 500 ms, 1000/1000
    /// kbit/s, 10%) become simee's `network loss`, read back by `network_state`.
    #[test]
    fn loss_presets_and_loss_pct_map_to_simees_network_loss() {
        let (mut s, root, _adb, emulator) = session("loss");
        let out = run(&mut s, "network_shape", json!({"preset": "lossy"})).expect("lossy");
        assert_eq!(out["profile"], profile("lossy"));
        assert_eq!(out["commands"], json!(["network speed 1000:2000", "network delay 100", "network loss 10"]));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("lossy"));
        let out = run(&mut s, "network_shape", json!({"preset": "very-bad"})).expect("very-bad");
        assert_eq!(out["profile"], profile("very-bad"));
        assert_eq!(out["commands"], json!(["network speed 1000:1000", "network delay 500"]), "the loss is already 10%");
        // loss_pct alone changes only the loss; over 100 is capped as on iOS.
        let out = run(&mut s, "network_shape", json!({"loss_pct": 30})).expect("loss_pct");
        assert_eq!(out["commands"], json!(["network loss 30"]));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"]["loss_pct"], 30);
        assert_eq!(run(&mut s, "network_shape", json!({"loss_pct": 400})).expect("capped")["commands"], json!(["network loss 100"]));
        // A preset without loss clears it; so does network_clear.
        assert_eq!(run(&mut s, "network_shape", json!({"preset": "3g"})).expect("3g")["commands"][2], "network loss none");
        run(&mut s, "network_shape", json!({"loss_pct": 5})).expect("loss again");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert_eq!(shaping(&emulator).last().map(String::as_str), Some("network loss none"));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("none"));
        std::fs::remove_dir_all(root).ok();
    }

    /// The stock emulator's console has no packet loss: loss is refused there before anything
    /// runs, saying why, while the rest still shapes and clear sends no loss command.
    #[test]
    fn the_stock_emulator_refuses_loss_and_says_why() {
        let (mut s, root, adb, emulator) = session_as("stockloss", Emu::Stock);
        for p in [json!({"loss_pct": 10}), json!({"preset": "lossy"}), json!({"preset": "very-bad"})] {
            let err = run(&mut s, "network_shape", p.clone()).expect_err("refused");
            assert!(err.contains("`loss_pct`") && err.contains("stock emulator") && err.contains("no `network loss`"), "{p}: {err}");
        }
        assert!(adb.calls().is_empty(), "{:?}", adb.calls());
        assert!(emulator.console.lock().expect("console").is_empty());
        // No loss asked for: shaped as before, and loss 0 is no request.
        let out = run(&mut s, "network_shape", json!({"preset": "3g", "loss_pct": 0})).expect("3g");
        assert_eq!(out["commands"], json!(["network speed 330:780", "network delay 200"]));
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(!shaping(&emulator).iter().any(|c| c.starts_with("network loss")), "{:?}", shaping(&emulator));
        std::fs::remove_dir_all(root).ok();
    }

    /// An emu built before `network loss` advertises `emulator=simee` yet answers `KO:  bad
    /// sub-command` to it: clear must not send it, and must still undo everything else.
    #[test]
    fn network_clear_succeeds_on_an_emu_that_has_no_loss_command() {
        let (mut s, root, adb, emulator) = session_as("oldemu", Emu::Old);
        run(&mut s, "network_shape", json!({"preset": "lte", "offline": true})).expect("shape");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(!shaping(&emulator).iter().any(|c| c.starts_with("network loss")), "{:?}", shaping(&emulator));
        assert!(
            shaping(&emulator).ends_with(&["network speed full".to_owned(), "network delay none".to_owned()]),
            "{:?}",
            shaping(&emulator)
        );
        assert_eq!(adb.calls().last().map(String::as_str), Some("shell cmd connectivity airplane-mode disable"));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("none"));
        std::fs::remove_dir_all(root).ok();
    }

    /// A loss step that fails doesn't leave the rest undone: speed, delay and airplane mode are
    /// cleared, and the failure is reported afterwards.
    #[test]
    fn network_clear_finishes_the_rest_when_the_loss_step_fails() {
        let (mut s, root, adb, emulator) = session("clearfail");
        run(&mut s, "network_shape", json!({"preset": "lossy", "offline": true})).expect("shape");
        emulator.loss_fails.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = run(&mut s, "network_clear", json!({})).expect_err("loss failed");
        assert!(err.contains("network loss"), "{err}");
        assert!(shaping(&emulator).contains(&"network speed full".to_owned()), "{:?}", shaping(&emulator));
        assert!(shaping(&emulator).contains(&"network delay none".to_owned()), "{:?}", shaping(&emulator));
        assert_eq!(adb.calls().last().map(String::as_str), Some("shell cmd connectivity airplane-mode disable"));
        std::fs::remove_dir_all(root).ok();
    }

    /// Loss under 0.5% reads back as 0, but `loss_pct: 0` still removes it.
    #[test]
    fn a_loss_under_half_a_percent_is_cleared_by_loss_pct_zero() {
        let (mut s, root, _adb, emulator) = session("tinyloss");
        emulator.network.lock().expect("network").set_loss("0.4").expect("loss");
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"]["loss_pct"], 0);
        let out = run(&mut s, "network_shape", json!({"loss_pct": 0})).expect("shape");
        assert_eq!(out["commands"], json!(["network loss none"]));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn connections_are_ios_rows_with_each_sockets_uid() {
        let (mut s, root, _adb, _emulator) = session("conns");
        let rows = run(&mut s, "connections", json!({})).expect("connections");
        let rows = rows.as_array().expect("rows");
        assert_eq!(
            rows[0],
            json!({"pid": 612, "process": "system_server", "protocol": "TCP", "local": "*:8080", "remote": "", "state": "LISTEN", "uid": 1000})
        );
        assert_eq!(
            rows[1],
            json!({"pid": 4321, "process": "com.example.app", "protocol": "TCP", "local": "10.0.2.15:41394", "remote": "216.58.46.46:443",
                "state": "ESTABLISHED", "uid": 10086})
        );
        assert_eq!(rows[2]["local"], "[::ffff:10.0.2.15]:45056");
        let udp = rows.iter().find(|r| r["protocol"] == "UDP").expect("udp");
        assert_eq!(
            udp,
            &json!({"pid": null, "process": "uid 1021", "protocol": "UDP", "local": "*:5353", "remote": "", "state": "", "uid": 1021})
        );
        std::fs::remove_dir_all(root).ok();
    }

    /// `bytes` is asked for: the guest's `ss` runs in the same adb call, and a TCP socket it lists
    /// has its counters, joined on its inode. Every other row (a listener, UDP, a socket `ss`
    /// doesn't list) has none of the keys; and without `bytes` no row does, and `ss` isn't run.
    /// With `bytes`, a TCP socket whose connection crossed emu's NAT also has `opened`, from the
    /// console's `network flows`.
    #[test]
    fn connections_carry_bytes_only_when_asked() {
        let (mut s, root, adb, emulator) = session("connbytes");
        let (local, remote) = ("10.0.2.15:41394".parse().expect("local"), "216.58.46.46:443".parse().expect("remote"));
        emulator.nat_flows.lock().expect("flows").opened_tcp(local, remote, 1_796_000_000_100);
        let plain = run(&mut s, "connections", json!({})).expect("connections");
        let plain = plain.as_array().expect("rows");
        assert!(plain.iter().all(|r| r.get("bytes_in").is_none() && r.get("bytes_out").is_none()), "{plain:?}");
        assert_eq!(run(&mut s, "connections", json!({"bytes": false})), Ok(Value::Array(plain.clone())));
        let rows = run(&mut s, "connections", json!({"bytes": true})).expect("connections");
        let rows = rows.as_array().expect("rows");
        assert_eq!(rows.len(), plain.len());
        assert_eq!((&rows[1]["bytes_in"], &rows[1]["bytes_out"]), (&json!(51_200), &json!(1_900)));
        assert_eq!(rows[1]["opened"], json!(1_796_000_000_100u64), "its SYN's time at the NAT");
        for (i, row) in rows.iter().enumerate().filter(|(i, _)| *i != 1) {
            assert_eq!(row, &plain[i], "row {i} has no counters to add");
            assert!(row.get("opened").is_none(), "no NAT flow has row {i}'s ends");
        }
        let mut with = rows[1].clone();
        with.as_object_mut().expect("object").retain(|k, _| k != "bytes_in" && k != "bytes_out" && k != "opened");
        assert_eq!(with, plain[1], "the counters and open time are the only difference");
        let asked = emulator.console.lock().expect("console").iter().filter(|c| *c == "network flows").count();
        assert_eq!(asked, 1, "the console is asked only with bytes");
        let calls = adb.calls();
        assert_eq!(calls.iter().filter(|c| c.contains("@net:ss")).count(), 1, "ss ran in the one call that asked: {calls:?}");
        assert_eq!(calls.len(), 3, "one adb call per listing: {calls:?}");
        run(&mut s, "connections", json!({"bytes": "yes"})).expect_err("a bool");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn traffic_is_bytes_per_app_uid_busiest_first() {
        let (mut s, root, _adb, _emulator) = session("traffic");
        assert_eq!(
            run(&mut s, "traffic", json!({})),
            Ok(json!([
                {"pid": 4321, "process": "com.example.app", "bytes_in": 123_456, "bytes_out": 23_456, "uid": 10086},
                {"pid": null, "process": "system", "bytes_in": 4096, "bytes_out": 2048, "uid": 1000},
            ]))
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn docs_api_rows_agree_with_the_method_table() {
        let api = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/api.md")).expect("docs/api.md");
        for (method, params, doc) in crate::METHODS.iter().filter(|(m, ..)| SHARED.contains(m) || IOS_ONLY.contains(m)) {
            let platforms: Vec<&str> = crate::platforms(method).iter().map(|p| p.label()).collect();
            let row = format!("| `{method}` | {} | {} | {} |", platforms.join(", "), params.replace('|', "\\|"), doc.replace('|', "\\|"));
            assert!(api.lines().any(|l| l == row), "docs/api.md's row for `{method}` differs from METHODS; it should be\n{row}");
        }
    }
}
