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
//! - `port_reverse` (#168): `adb reverse` mappings, a device port reaching a host port, kept in the
//!   AVD's `simee/port_reverse.json` so a boot through simee puts them back (adbd forgets them
//!   when the device stops, [`restore_reverses`]) and deleting the AVD clears them with its
//!   directory. iOS has none: a simulator shares the Mac's network (the method's help says so).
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
    ("bundle_id", "the emulator's NAT shapes the whole device, not one app"),
    ("rules", "the emulator's NAT shapes the whole device, not one host"),
    ("port_base", "a source-port range is for the iOS in-process shaper"),
    ("port_count", "a source-port range is for the iOS in-process shaper"),
    ("proxy", "the emulator's NAT shapes every flow, with no proxy"),
    ("inject", "the shaper is injected into a simulator's processes"),
];

/// Dispatches the Android network methods.
pub fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "network_shape" => shape(android, d, p),
        "network_state" => {
            let (profile, lines, _) = current(android, d)?;
            let key = key(d);
            let port = crate::inspect::with_proxies(|m| m.get(&key).map(|px| px.port));
            let mut out =
                json!({"profile": profile, "proxy_port": port, "injected": false, "boot_injected": false, "network_status": lines});
            if let Some(fail) = d.network_fail() {
                out["fail"] = json!(fail);
            }
            if let (Some(o), Value::Object(i)) = (out.as_object_mut(), inspect_state(android, d)) {
                o.extend(i);
            }
            Ok(out)
        }
        "network_flows" | "network_stats" if !p["bundle_id"].is_null() => Err("`bundle_id` is for an iOS simulator, whose \
             proxy knows the app behind each connection. On Android filter by `host`"
            .into()),
        "network_flows" => crate::inspect::flows(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}"),
        "network_stats" => crate::inspect::stats(&key(d), p, "no inspection proxy for this device; call network_inspect {on: true}"),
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
            if d.network_fail().is_some() {
                failures.extend(d.set_network_fail(android, None).err());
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
            // The names the guest resolved through emu's NAT (#651): one console command, simee's emu only.
            let with_dns = crate::params::opt_bool(p, "dns")?.unwrap_or(false);
            let lookups = d.nat_dns().unwrap_or_default();
            let names = sim_core::dns::NameMap::from_lookups(&lookups);
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis() as u64);
            let mut rows: Vec<Value> = sockets.iter().map(|s| connection(s, &names, now)).collect();
            if with_dns {
                rows.extend(lookups.iter().map(dns_row));
            }
            Ok(Value::Array(rows))
        }
        "port_reverse" => port_reverse(android, d, p),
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
    let fail = crate::params::network_fail(p)?;
    if fail.as_ref().is_some_and(Option::is_some) && crate::inspect::state(&key(d)).0 {
        return Err(crate::inspect::FAIL_INSPECTED.into());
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
    let mut out = json!({"profile": want, "proxy_port": null, "injected": false, "inject_mode": "none"});
    if let Some(fail) = &fail {
        let (sent, flushed) = d.set_network_fail(android, fail.as_ref())?;
        commands.extend(sent);
        if let Some(report) = d.network_fail() {
            out["fail"] = json!(report);
            out["dns_flushed"] = json!(flushed);
        }
    }
    out["commands"] = json!(commands);
    Ok(out)
}

/// One `port_reverse` mapping: the device's `device_port` reaches the host's `host_port`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Reverse {
    pub device_port: u16,
    pub host_port: u16,
}

/// The mappings simee keeps for an AVD, in its state directory (`<avd>/simee/`).
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ReverseRecord {
    reverses: Vec<Reverse>,
}

const REVERSE_FILE: &str = "port_reverse.json";

fn reverse_path(d: &Device) -> Result<std::path::PathBuf, String> {
    d.state_dir()
        .map(|dir| dir.join(REVERSE_FILE))
        .ok_or_else(|| format!("{} has no AVD directory to keep its port reverses in", d.info.name))
}

/// The recorded mappings, sorted by device port; none when nothing was recorded. A record that
/// can't be read is an error, never taken for an empty one (an `add` would overwrite it).
pub fn read_reverses(d: &Device) -> Result<Vec<Reverse>, String> {
    let path = reverse_path(d)?;
    match std::fs::read(&path) {
        Ok(bytes) => {
            let mut rec: ReverseRecord =
                serde_json::from_slice(&bytes).map_err(|e| format!("{} can't be read: {e}; remove it to start over", path.display()))?;
            rec.reverses.sort();
            Ok(rec.reverses)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Writes the record whole (a temporary file renamed over it); with no mappings left the file goes.
fn write_reverses(d: &Device, reverses: &[Reverse]) -> Result<(), String> {
    let path = reverse_path(d)?;
    if reverses.is_empty() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
            _ => Ok(()),
        };
    }
    let dir = path.parent().ok_or("a port reverse record needs a directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!("{REVERSE_FILE}.{}", std::process::id()));
    let text = serde_json::to_vec_pretty(&ReverseRecord { reverses: reverses.to_vec() }).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// A TCP port parameter: a whole number from 1 to 65535.
fn port_param(p: &Value, key: &str) -> Result<Option<u16>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a TCP port from 1 to 65535, not {v}")),
    }
}

/// `port_reverse {action: add|list|remove}`: `adb reverse tcp:<device_port> tcp:<host_port>` on
/// a running device, recorded per AVD so [`restore_reverses`] puts it back after a boot. `add`
/// on a stopped device records the mapping for its next boot; `host_port` defaults to
/// `device_port`. Every action answers the mappings as `list` does.
fn port_reverse(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let call = reverse_request(p)?;
    let probe = crate::params::opt_bool(p, "probe")?.unwrap_or(false);
    let adb = || d.adb(android);
    let mut recorded = read_reverses(d)?;
    match call {
        ReverseCall::List => {}
        ReverseCall::Add(want) => {
            // adb before the record: a refusal (its port taken, adbd closed) leaves the record as it was.
            if d.running.is_some() {
                adb()?.reverse(want.device_port, want.host_port)?;
            }
            recorded.retain(|r| r.device_port != want.device_port);
            recorded.push(want);
            recorded.sort();
            write_reverses(d, &recorded)?;
        }
        ReverseCall::Remove(device_port) => {
            let was_recorded = recorded.iter().any(|r| r.device_port == device_port);
            if d.running.is_some() {
                let adb = adb()?;
                let live = adb.reverse_tunnels()?.iter().any(|t| t.listen == device_port);
                if live {
                    adb.remove_reverse(device_port)?;
                } else if !was_recorded {
                    return Err(format!("no port reverse on device port {device_port}"));
                }
            } else if !was_recorded {
                return Err(format!("no port reverse on device port {device_port}"));
            }
            recorded.retain(|r| r.device_port != device_port);
            write_reverses(d, &recorded)?;
        }
    }
    let mut out = reverses_json(android, d, &recorded)?;
    if probe && d.running.is_some() {
        let adb = adb()?;
        probe_reverses(&mut out["reverses"], |line| adb.shell_output(line, PROBE_LIMIT).map(|(_, out)| out))?;
    }
    Ok(out)
}

/// How long one probe's shell may take: the probe itself ends within about a second.
const PROBE_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Adds `reachable` (and `unreachable_reason` when it isn't true) to each of `rows` the device
/// holds, by one connection from the guest a row. An immediate close is asked again, as
/// AutoMobile does: a server may drop one connection.
pub fn probe_reverses(rows: &mut Value, sh: impl Fn(&str) -> Result<String, String>) -> Result<(), String> {
    use sim_core::port_probe::{Probe, command, parse};
    for row in rows.as_array_mut().into_iter().flatten().filter(|r| r["active"] == true) {
        let line = command(row["device_port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or_default());
        let mut found = parse(&sh(&line)?);
        if found == Probe::Closed {
            found = parse(&sh(&line)?);
        }
        let (reachable, why) = found.answer();
        row["reachable"] = json!(reachable);
        if let Some(why) = why {
            row["unreachable_reason"] = json!(why);
        }
    }
    Ok(())
}

/// What a `port_reverse` call asks for.
pub enum ReverseCall {
    List,
    Add(Reverse),
    Remove(u16),
}

/// `port_reverse`'s action and ports, checked before anything is read from the device or its
/// record ([`crate::android::EARLY`] reads it too).
pub fn reverse_request(p: &Value) -> Result<ReverseCall, String> {
    let action = crate::params::str_param(p, "action").unwrap_or("list");
    let (device_port, host_port) = (port_param(p, "device_port")?, port_param(p, "host_port")?);
    if crate::params::opt_bool(p, "probe")? == Some(true) && action == "remove" {
        return Err("`port_reverse` remove takes no `probe`: list or add probes the mappings that are left".into());
    }
    match action {
        "list" if device_port.is_some() || host_port.is_some() => {
            Err("`port_reverse` list takes no ports; remove takes `device_port`, add both".into())
        }
        "list" => Ok(ReverseCall::List),
        "add" => {
            let device_port = device_port.ok_or("`port_reverse` add needs `device_port` (and `host_port`, which defaults to it)")?;
            Ok(ReverseCall::Add(Reverse { device_port, host_port: host_port.unwrap_or(device_port) }))
        }
        "remove" => {
            let device_port = device_port.ok_or("`port_reverse` remove needs `device_port`")?;
            if host_port.is_some() {
                return Err("`port_reverse` remove takes `device_port` only: a device port has one mapping".into());
            }
            Ok(ReverseCall::Remove(device_port))
        }
        other => Err(format!("`action` takes add, list or remove, not `{other}`")),
    }
}

/// The mappings: each recorded one with whether the device holds it now (`active`, null while it
/// is stopped), then any the device holds that simee didn't record (another tool's `adb reverse`)
/// with `recorded: false`.
fn reverses_json(android: &Android, d: &Device, recorded: &[Reverse]) -> Result<Value, String> {
    let live: Option<Vec<Reverse>> = match &d.running {
        None => None,
        Some(_) => {
            Some(d.adb(android)?.reverse_tunnels()?.into_iter().map(|t| Reverse { device_port: t.listen, host_port: t.target }).collect())
        }
    };
    let mut rows: Vec<Value> = recorded
        .iter()
        .map(|r| {
            let active = live.as_ref().map(|l| l.contains(r));
            json!({"device_port": r.device_port, "host_port": r.host_port, "recorded": true, "active": active})
        })
        .collect();
    for r in live.iter().flatten().filter(|l| !recorded.iter().any(|r| r.device_port == l.device_port)) {
        rows.push(json!({"device_port": r.device_port, "host_port": r.host_port, "recorded": false, "active": true}));
    }
    let mut out = json!({"running": d.running.is_some(), "reverses": rows});
    if d.running.is_none() && !recorded.is_empty() {
        out["note"] = json!("the device is stopped: its recorded reverses are made when simee boots it");
    }
    Ok(out)
}

/// Puts back the reverses recorded for the AVD `udid` once it has booted (adbd forgot them when it
/// stopped): each one that fails says why, and the rest still go. Nothing recorded is nothing to do.
/// `boot` in `android.rs` calls it once the device is up.
pub fn restore_reverses(android: &Android, udid: &str) -> Vec<String> {
    let d = match android.device(udid) {
        Ok(d) => d,
        Err(e) => return vec![e],
    };
    let recorded = match read_reverses(&d) {
        Ok(r) if r.is_empty() => return Vec::new(),
        Ok(r) => r,
        Err(e) => return vec![e],
    };
    let adb = match d.adb(android) {
        Ok(adb) => adb,
        Err(e) => return vec![e],
    };
    recorded.iter().filter_map(|r| adb.reverse(r.device_port, r.host_port).err().map(|e| format!("tcp:{}: {e}", r.device_port))).collect()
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
            Some("manual" | "image") => crate::params::str_param(p, "trust") == Some("manual"),
            Some(other) => {
                return Err(format!(
                    "`trust` takes \"manual\" (on an image without root) or \"image\" (through emu's image), not `{other}`"
                ));
            }
        };
        // Through emu's image (#713): asked for, or the default for an AVD simee's emu runs whose
        // image has no root (a Play Store image) and that wasn't asked for the manual path.
        let avd_dir = d.running.as_ref().filter(|r| r.simee).and(d.avd.as_ref()).map(|a| a.dir.clone());
        let image_dir = match (crate::params::str_param(p, "trust"), avd_dir) {
            (Some("image"), None) => {
                return Err("`trust: \"image\"` needs an AVD simee's emu runs (the stock emulator never reads the declaration)".into());
            }
            (Some("image"), dir) => dir,
            (None, Some(dir)) if !adb.ca_listing()?.root => Some(dir),
            _ => None,
        };
        // Which stores, and which files in them, before anything changes: refused here without
        // root unless manual. Through the image, the patch emu's next boot would lay is planned
        // now, so an image that can't take the CA (#2279) is refused before anything changes.
        if let (Some(_), Some(avd)) = (&image_dir, &d.avd) {
            image_can_take(avd, pem)?;
        }
        let trust = match image_dir {
            Some(_) => None,
            None => Some(adb.plan_inspection_ca(pem, manual)?),
        };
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
        if let Some(t) = &trust {
            if let Some(n) = &t.system {
                rec.add_android_name(n);
            }
            if let Some(n) = &t.user {
                rec.add_android_user_name(n);
            }
            rec.android_manual |= manual && t.plan == sim_core::ca_trust::AndroidPlan::Manual;
            rec.trust_note = t.plan.note();
        } else {
            rec.android_image = true;
            rec.trust_note = Some(sim_android::inspect::IMAGE_TRUST_NOTE.into());
        }
        rec.proxy_port = Some(port);
        rec.guest_proxy = Some(guest.clone());
        let undo = |trusted: bool| {
            if let (true, Some(t)) = (trusted, &trust) {
                let (system, user): (Vec<String>, Vec<String>) = (t.system.iter().cloned().collect(), t.user.iter().cloned().collect());
                let _ = adb.distrust_inspection_ca(&system, &user, std::slice::from_ref(&sha), &boot, rec.android_manual);
            }
            if let (true, Some(dir)) = (trusted, &image_dir) {
                let _ = sim_android::inspect::distrust_through_image(dir, std::slice::from_ref(&sha));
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
        let trusted = match (&trust, &image_dir) {
            (Some(t), _) => adb.trust_inspection_ca(t, pem),
            (None, Some(dir)) => sim_android::inspect::trust_through_image(dir, pem).map(|_| ()),
            (None, None) => Err("no way to trust the simee CA".into()),
        };
        if let Err(e) = trusted {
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
            "ca": crate::inspect::ca_info(&ca), "trust": trust.as_ref().map_or_else(|| "image: emu's system store at each boot".to_owned(), |t| t.plan.summary()),
            "body_limit": limit});
        if image_dir.is_some() {
            out["reboot_required"] = true.into();
        }
        if let Some(note) = &rec.trust_note {
            out["trust_note"] = note.clone().into();
        }
        Ok(out)
    }
}

/// Whether emu's next boot of `avd` can lay the CA `pem` (with those already declared) over its
/// system image: `Err` says why not and what to do instead.
#[cfg(feature = "inspect")]
fn image_can_take(avd: &emu_avd::Avd, pem: &str) -> Result<(), String> {
    let mut certs = emu_avd::system_ca::declared(&avd.dir).0;
    let cert = sim_core::cert::Cert::parse_text(pem)?;
    if !certs.iter().any(|c| c.sha256 == cert.sha256) {
        certs.push(cert);
    }
    emu_avd::system_ca::for_avd(avd, &certs).map(|_| ()).map_err(|why| {
        format!(
            "emu can't add the simee CA to this AVD's system image ({why}); `trust: \"manual\"` leaves the certificate for you to install"
        )
    })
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
    // Through emu's image (#713): the declaration goes, whatever the record says (withdrawing
    // what isn't there is nothing); the guest drops the CA at its next boot.
    let (removed, image_withdrawn) = match &d.avd {
        Some(avd) => match sim_android::inspect::distrust_through_image(&avd.dir, &shas) {
            Ok(w) => (removed || w, w),
            Err(e) => {
                failures.push(e);
                (removed, false)
            }
        },
        None => (removed, false),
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
            if image_withdrawn {
                out["reboot_required"] = true.into();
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
    let image = d.avd.as_ref().is_some_and(|a| sim_android::inspect::image_trusts(&a.dir, &shas));
    v["stale"]["trusted"] = (image || adb.trusts_inspection_ca(&system, &user, &shas).unwrap_or(false)).into();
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
/// A `connections` row. `host` is the name a lookup returned for the remote address, as of when
/// the socket opened (else `now`); a row with none keeps only its address.
fn connection(s: &sim_android::net::Socket, names: &sim_core::dns::NameMap, now: u64) -> Value {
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
    if !s.remote.ip().is_unspecified()
        && let Some(name) = names.name(s.remote.ip(), s.opened.unwrap_or(now))
    {
        out["host"] = json!(name);
    }
    out
}

/// A `connections {dns: true}` row: one lookup the NAT saw.
fn dns_row(l: &sim_core::dns::Lookup) -> Value {
    let cnames: Vec<&str> = l
        .answers
        .iter()
        .filter_map(|a| match &a.data {
            sim_core::dns::Data::Cname(n) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    json!({"kind": "dns", "id": l.id, "name": l.name, "type": sim_core::dns::type_name(l.qtype), "rcode": l.rcode.map(sim_core::dns::rcode_name),
        "addresses": l.addrs().map(|a| a.to_string()).collect::<Vec<_>>(), "cnames": cnames, "asked": l.asked_ms, "answered": l.answered_ms})
}
