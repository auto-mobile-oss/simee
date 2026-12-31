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
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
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
pub(crate) struct Reverse {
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
pub(crate) fn read_reverses(d: &Device) -> Result<Vec<Reverse>, String> {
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
fn probe_reverses(rows: &mut Value, sh: impl Fn(&str) -> Result<String, String>) -> Result<(), String> {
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
pub(crate) enum ReverseCall {
    List,
    Add(Reverse),
    Remove(u16),
}

/// `port_reverse`'s action and ports, checked before anything is read from the device or its
/// record ([`crate::android::EARLY`] reads it too).
pub(crate) fn reverse_request(p: &Value) -> Result<ReverseCall, String> {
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
pub(crate) fn restore_reverses(android: &Android, udid: &str) -> Vec<String> {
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

#[cfg(all(test, unix))]
mod tests {
    use serde_json::{Value, json};
    use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator, fake_old_emulator, fake_stock_emulator};

    use crate::session::Session;
    use crate::table::call;

    /// The methods Android has, and the ones that stay iOS's (each says why in its help).
    const SHARED: &[&str] = &[
        "network_shape",
        "network_state",
        "network_clear",
        "network_flows",
        "network_stats",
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
        let label = on["ca"]["label"].as_str().expect("label");
        assert!(label.starts_with("simee inspection CA "), "{on}");
        assert_eq!(on["ca"]["subject"], json!(format!("O=simee, CN={label}")), "as inspect_ca says it");
        assert!(on["ca"].get("key").is_none() && !on.to_string().contains("PRIVATE KEY"), "never the key");
        assert!(on["trust"].as_str().is_some_and(|t| t.contains("user store")) && on.get("trust_note").is_none(), "{on}");
        assert!(adb.ca_trusted());
        assert_eq!(adb.ca_names("ca.user").len(), 1, "Chrome's store too (#873)");
        assert_eq!(adb.http_proxy(), Some(format!("10.0.2.2:{port}")));
        let state = run(&mut s, "network_state", json!({})).expect("state");
        assert_eq!((state["inspecting"].clone(), state["proxy_port"].clone()), (json!(true), json!(port)));
        assert!(state.get("trust_note").is_none(), "{state}");
        assert_eq!(run(&mut s, "network_flows", json!({})), Ok(json!([])));
        let sums = run(&mut s, "network_stats", json!({"status": "failed"})).expect("stats");
        assert_eq!(
            (&sums["requests"], &sums["hosts"], &sums["next_seq"], &sums["p50_ms"]),
            (&json!(0), &json!([]), &json!(1), &Value::Null)
        );
        for (p, why) in [
            (json!({"status": "bad"}), "5xx"),
            (json!({"limit": 0}), "count from 1"),
            (json!({"method": ""}), "non-empty"),
            (json!({"bundle_id": "com.a"}), "iOS"),
        ] {
            assert!(run(&mut s, "network_flows", p).expect_err(why).contains(why));
        }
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

    /// Under the stock emulator, an image without `su` (google_play) can't take a CA in any store: by default inspection is
    /// refused with what to do and nothing changes; `trust: "manual"` leaves the certificate for
    /// the person to install, says how while on, and off says the installed CA stays (#873).
    #[cfg(feature = "inspect")]
    #[test]
    fn network_inspect_on_an_image_without_root_is_refused_unless_manual() {
        let (mut s, root, adb, _emulator) = session_named("inspect-noroot", Emu::Stock, "unrooted");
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

    /// An AVD simee's emu runs whose image has no root (google_play) is trusted through emu's
    /// image (#713): the CA is declared in the AVD's directory, nothing is written to the guest's
    /// stores, the answer says to reboot, and off withdraws it.
    #[cfg(feature = "inspect")]
    #[test]
    fn network_inspect_without_root_declares_the_ca_through_the_image_and_off_withdraws_it() {
        let (mut s, root, adb, _emulator) = session_with("inspect-image", Emu::Simee, "imaged", Some(Sys::Ext4));
        let run = |s: &mut Session, method: &str, p: Value| run_on(s, "imaged", method, p);
        let avd_dir = s.android.backend().device("imaged").expect("device").avd.as_ref().expect("avd").dir.clone();
        let sha = sim_netshape::inspect::pem_sha256(crate::inspect::ca().expect("ca").pem()).expect("sha");
        adb.no_root();
        let on = run(&mut s, "network_inspect", json!({"on": true})).expect("on");
        assert!(sim_android::inspect::image_trusts(&avd_dir, std::slice::from_ref(&sha)), "declared: {on}");
        assert_eq!(on["reboot_required"], json!(true), "{on}");
        assert!(on["trust_note"].as_str().is_some_and(|n| n.contains("next boot")), "{on}");
        assert!(!adb.ca_trusted() && !adb.ca_offered() && adb.http_proxy().is_some(), "the guest's stores are untouched");
        assert!(crate::inspect::read_record("android:imaged").is_some_and(|r| r.android_image));
        let off = run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        assert_eq!((off["ca_removed"].clone(), off["reboot_required"].clone()), (json!(true), json!(true)), "{off}");
        assert!(!sim_android::inspect::image_trusts(&avd_dir, std::slice::from_ref(&sha)) && adb.http_proxy().is_none());
        // The manual path stays available, and declares nothing.
        let manual = run(&mut s, "network_inspect", json!({"on": true, "trust": "manual"})).expect("manual");
        assert!(manual.get("reboot_required").is_none() && !sim_android::inspect::image_trusts(&avd_dir, &[sha]), "{manual}");
        run(&mut s, "network_inspect", json!({"on": false})).expect("off");
        std::fs::remove_dir_all(root).ok();
    }

    /// An image emu can't lay the CA over (#2279; here a file that is no disk) is refused before
    /// anything changes, with the manual path named; an EROFS system (a Play Store image, here for x86_64) takes it.
    #[cfg(feature = "inspect")]
    #[test]
    fn network_inspect_through_an_image_that_cant_take_the_ca_is_refused_up_front() {
        let (mut s, root, adb, _emulator) = session_named("inspect-image-cant", Emu::Simee, "imagedcant");
        let avd_dir = s.android.backend().device("imagedcant").expect("device").avd.as_ref().expect("avd").dir.clone();
        adb.no_root();
        let err = run_on(&mut s, "imagedcant", "network_inspect", json!({"on": true})).expect_err("no disk");
        assert!(err.contains("system image") && err.contains("trust: \"manual\""), "{err}");
        assert!(emu_avd::system_ca::declared(&avd_dir).0.is_empty() && adb.http_proxy().is_none(), "nothing changed");
        assert!(run_on(&mut s, "imagedcant", "network_flows", json!({})).is_err(), "no proxy left running");
        std::fs::remove_dir_all(root).ok();
        let (mut s, root, adb, _emulator) = session_with("inspect-image-erofs", Emu::Simee, "imagederofs", Some(Sys::Erofs));
        adb.no_root();
        let on = run_on(&mut s, "imagederofs", "network_inspect", json!({"on": true})).expect("EROFS");
        assert_eq!(on["reboot_required"], json!(true), "{on}");
        run_on(&mut s, "imagederofs", "network_inspect", json!({"on": false})).expect("off");
        std::fs::remove_dir_all(root).ok();
    }

    /// `trust: "image"` on a rooted AVD declares too (and leaves the guest's stores alone); the
    /// stock emulator never reads the declaration, so it is refused there.
    #[cfg(feature = "inspect")]
    #[test]
    fn trust_image_is_asked_for_and_refused_under_the_stock_emulator() {
        let (mut s, root, adb, _emulator) = session_with("inspect-image-rooted", Emu::Simee, "imagedroot", Some(Sys::Erofs));
        let on = run_on(&mut s, "imagedroot", "network_inspect", json!({"on": true, "trust": "image"})).expect("on");
        assert!(on["trust"].as_str().is_some_and(|t| t.starts_with("image")) && !adb.ca_trusted(), "{on}");
        run_on(&mut s, "imagedroot", "network_inspect", json!({"on": false})).expect("off");
        std::fs::remove_dir_all(root).ok();
        let (mut s, root, _adb, _emulator) = session_named("inspect-image-stock", Emu::Stock, "imagedstock");
        let err = run_on(&mut s, "imagedstock", "network_inspect", json!({"on": true, "trust": "image"})).expect_err("stock");
        assert!(err.contains("simee's emu"), "{err}");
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

    fn session(tag: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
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
    fn session_as(tag: &str, emu: Emu) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
        session_named(tag, emu, "phone")
    }

    /// A session whose AVD is `name`: the proxies are the process's, keyed by AVD name, so tests
    /// that inspect use a name no other test clears.
    fn session_named(tag: &str, emu: Emu, name: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
        session_with(tag, emu, name, None)
    }

    /// The system image an AVD of [`session_with`] has: a placeholder that is no
    /// disk and takes no CA, or one whose `system` is ext4 (arm64) or EROFS (x86_64). Only the
    /// `inspect` tests build those two.
    #[derive(Clone, Copy)]
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    enum Sys {
        Ext4,
        Erofs,
    }

    fn session_with(tag: &str, emu: Emu, name: &str, sys: Option<Sys>) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
        let root = sim_core::scratch::Scratch::short(&format!("sa-net-{tag}"));
        let abi = if matches!(sys, Some(Sys::Ext4)) { "arm64-v8a" } else { "x86_64" };
        let image = root.join(format!("sdk/system-images/android-36/google_apis/{abi}"));
        std::fs::create_dir_all(&image).expect("image dir");
        match sys {
            None => std::fs::write(image.join("system.img"), b"s").expect("system.img"),
            Some(Sys::Ext4) => drop(emu_avd::testing::system_img(&image, true)),
            Some(Sys::Erofs) => drop(emu_avd::testing::system_img_erofs(&image, true)),
        }
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create(name, &format!("system-images;android-36;google_apis;{abi}"), None).expect("create");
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
        emulator
            .console
            .lock()
            .expect("console")
            .iter()
            .filter(|c| c.starts_with("network ") && !matches!(c.as_str(), "network status" | "network fail"))
            .cloned()
            .collect()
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
        // loss_pct alone changes only the loss; over 100 is refused (#4192).
        let out = run(&mut s, "network_shape", json!({"loss_pct": 30})).expect("loss_pct");
        assert_eq!(out["commands"], json!(["network loss 30"]));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"]["loss_pct"], 30);
        assert_eq!(run(&mut s, "network_shape", json!({"loss_pct": 100})).expect("all")["commands"], json!(["network loss 100"]));
        assert!(run(&mut s, "network_shape", json!({"loss_pct": 400})).expect_err("over").contains("0 to 100"));
        // A preset without loss clears it; so does network_clear.
        assert_eq!(run(&mut s, "network_shape", json!({"preset": "3g"})).expect("3g")["commands"][2], "network loss none");
        run(&mut s, "network_shape", json!({"loss_pct": 5})).expect("loss again");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert_eq!(shaping(&emulator).last().map(String::as_str), Some("network loss none"));
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["profile"], profile("none"));
        std::fs::remove_dir_all(root).ok();
    }

    /// `fail` (#4769) goes to emu's `network fail` and the guest's DNS cache is emptied; how it
    /// stands is in `network_state`, and `none` or `network_clear` ends it.
    #[test]
    fn fail_goes_to_the_nat_and_reads_back() {
        let (mut s, root, adb, emulator) = session("netfail");
        let out = run(&mut s, "network_shape", json!({"fail": {"kind": "dns", "host": "a.test", "limit": 2}})).expect("fail");
        assert_eq!(out["commands"], json!(["network fail dns a.test 2 0"]));
        let want = json!({"kind": "dns", "host": "a.test", "limit": 2, "hits": 0, "ended": false});
        assert_eq!(out["fail"], want);
        assert!(adb.calls().iter().any(|c| c.contains("dnsresolver")), "{:?}", adb.calls());
        assert_eq!(run(&mut s, "network_state", json!({})).expect("state")["fail"], want);
        let out = run(&mut s, "network_shape", json!({"fail": {"kind": "none"}})).expect("none");
        assert_eq!((&out["commands"], &out["fail"]), (&json!(["network fail none"]), &Value::Null));
        run(&mut s, "network_shape", json!({"fail": {"kind": "refused"}})).expect("all");
        assert_eq!(run(&mut s, "network_clear", json!({})), Ok(Value::Null));
        assert!(run(&mut s, "network_state", json!({})).expect("state").get("fail").is_none());
        for (p, why) in [
            (json!({"kind": "reset"}), "bad `fail`"),
            (json!({"kind": "dns", "path": "/x"}), "path"),
            (json!({"kind": "dns", "limit": 0}), "fail.limit"),
        ] {
            let err = run(&mut s, "network_shape", json!({"fail": p})).expect_err("refused");
            assert!(err.contains(why), "{err}");
        }
        drop(emulator);
        std::fs::remove_dir_all(root).ok();
        let (mut s, root, _adb, emulator) = session_as("stockfail", Emu::Stock);
        let err = run(&mut s, "network_shape", json!({"fail": {"kind": "refused"}})).expect_err("stock");
        assert!(err.contains("stock emulator") && err.contains("network fail"), "{err}");
        drop(emulator);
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

    /// A lookup the NAT saw names the socket to the address it returned (#651); a socket to an
    /// address no lookup returned keeps only its address. With `dns`, the lookups follow as rows.
    #[test]
    fn connections_name_their_hosts_from_the_nats_dns_log() {
        let (mut s, root, _adb, emulator) = session("conndns");
        let guest = "10.0.2.15:40000".parse().expect("guest");
        let query = b"\x00\x07\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x03www\x06google\x03com\x00\x00\x01\x00\x01";
        let mut answer = query.to_vec();
        answer[2] = 0x81;
        answer[7] = 1;
        answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 216, 58, 46, 46]);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_millis() as u64;
        {
            let flows = emulator.nat_flows.lock().expect("flows");
            flows.dns.record(now - 20, guest, false, query);
            flows.dns.record(now - 10, guest, true, &answer);
        }
        let rows = run(&mut s, "connections", json!({})).expect("connections");
        let rows = rows.as_array().expect("rows");
        let named = rows.iter().find(|r| r["remote"] == "216.58.46.46:443").expect("the app's socket");
        assert_eq!(named["host"], "www.google.com", "{named}");
        assert_eq!(named["remote"], "216.58.46.46:443", "the address stays beside the name");
        let mapped = rows.iter().find(|r| r["remote"] == "[::ffff:216.58.46.46]:443").expect("the v4-mapped socket");
        assert_eq!(mapped["host"], "www.google.com", "a v4-mapped address is the same address");
        let others: Vec<&Value> = rows.iter().filter(|r| !r["remote"].as_str().unwrap_or_default().contains("216.58.46.46")).collect();
        assert!(!others.is_empty());
        for r in others {
            assert!(r.get("host").is_none(), "no lookup returned its address, so no name: {r}");
        }
        assert!(rows.iter().all(|r| r.get("kind").is_none()), "lookups only with dns");
        let with = run(&mut s, "connections", json!({"dns": true})).expect("connections");
        let with = with.as_array().expect("rows");
        assert_eq!(with.len(), rows.len() + 1);
        assert_eq!(
            with.last(),
            Some(&json!({"kind": "dns", "id": 7, "name": "www.google.com", "type": "A", "rcode": "NOERROR", "addresses": ["216.58.46.46"],
                "cnames": [], "asked": now - 20, "answered": now - 10}))
        );
        run(&mut s, "connections", json!({"dns": 1})).expect_err("a bool");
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

    /// `port_reverse` straight through this module (as `android.rs` dispatches it), on `name`.
    fn reverse_call(s: &mut Session, name: &str, p: Value) -> Result<Value, String> {
        let android = s.android.backend().clone();
        let d = android.device(name)?;
        super::call(&android, &d, "port_reverse", &p)
    }

    fn record_of(s: &mut Session, name: &str) -> Option<Value> {
        let d = s.android.backend().device(name).expect("device");
        let text = std::fs::read_to_string(d.state_dir().expect("state dir").join("port_reverse.json")).ok()?;
        Some(serde_json::from_str(&text).expect("record json"))
    }

    fn serial_of(s: &mut Session, name: &str) -> String {
        s.android.backend().device(name).expect("device").running.expect("running").serial()
    }

    fn row(device_port: u16, host_port: u16, recorded: bool, active: Value) -> Value {
        json!({"device_port": device_port, "host_port": host_port, "recorded": recorded, "active": active})
    }

    /// #168: add makes `adb reverse tcp:<device> tcp:<host>` and records it, list reads the device's
    /// reverses against the record, remove takes both down; the ports reach adb as `tcp:` numbers.
    #[test]
    fn port_reverse_adds_lists_and_removes_through_adb_and_the_record() {
        let (mut s, root, adb, _emulator) = session_named("reverse", Emu::Simee, "rev");
        let empty = reverse_call(&mut s, "rev", json!({})).expect("list");
        assert_eq!(empty, json!({"running": true, "reverses": []}));
        let added = reverse_call(&mut s, "rev", json!({"action": "add", "device_port": 8081, "host_port": 9091})).expect("add");
        assert_eq!(added["reverses"], json!([row(8081, 9091, true, json!(true))]));
        // host_port defaults to device_port.
        reverse_call(&mut s, "rev", json!({"action": "add", "device_port": 3000})).expect("add, same port");
        let serial = serial_of(&mut s, "rev");
        assert_eq!(adb.reverses(), [format!("{serial} tcp:8081 tcp:9091"), format!("{serial} tcp:3000 tcp:3000")]);
        assert_eq!(
            record_of(&mut s, "rev"),
            Some(json!({"reverses": [{"device_port": 3000, "host_port": 3000}, {"device_port": 8081, "host_port": 9091}]}))
        );
        // A device port has one mapping: adding it again replaces it.
        reverse_call(&mut s, "rev", json!({"action": "add", "device_port": 8081, "host_port": 9092})).expect("replace");
        let list = reverse_call(&mut s, "rev", json!({"action": "list"})).expect("list");
        assert_eq!(list["reverses"], json!([row(3000, 3000, true, json!(true)), row(8081, 9092, true, json!(true))]));
        let removed = reverse_call(&mut s, "rev", json!({"action": "remove", "device_port": 8081})).expect("remove");
        assert_eq!(removed["reverses"], json!([row(3000, 3000, true, json!(true))]));
        assert_eq!(adb.reverses(), [format!("{serial} tcp:3000 tcp:3000")]);
        let err = reverse_call(&mut s, "rev", json!({"action": "remove", "device_port": 8081})).expect_err("gone");
        assert_eq!(err, "no port reverse on device port 8081");
        reverse_call(&mut s, "rev", json!({"action": "remove", "device_port": 3000})).expect("last");
        assert_eq!(record_of(&mut s, "rev"), None, "no mappings, no record");
        let reverse_calls: Vec<String> = adb.calls().into_iter().filter(|c| c.starts_with("reverse")).collect();
        assert_eq!(
            reverse_calls.iter().filter(|c| !c.ends_with("--list")).collect::<Vec<_>>(),
            [
                "reverse tcp:8081 tcp:9091",
                "reverse tcp:3000 tcp:3000",
                "reverse tcp:8081 tcp:9092",
                "reverse --remove tcp:8081",
                "reverse --remove tcp:3000",
            ]
        );
        std::fs::remove_dir_all(root).ok();
    }

    /// A reverse another tool made is listed as not recorded, and remove takes it down; a recorded
    /// one the device lost (a reboot outside simee) lists as inactive and still removes.
    #[test]
    fn port_reverse_lists_what_it_did_not_record_and_what_the_device_lost() {
        let (mut s, root, adb, _emulator) = session_named("reverse-other", Emu::Simee, "revo");
        let android = s.android.backend().clone();
        android.device("revo").and_then(|d| d.adb(&android)).expect("adb").reverse(5037, 5038).expect("another tool's");
        reverse_call(&mut s, "revo", json!({"action": "add", "device_port": 8081})).expect("add");
        let list = reverse_call(&mut s, "revo", json!({})).expect("list");
        assert_eq!(list["reverses"], json!([row(8081, 8081, true, json!(true)), row(5037, 5038, false, json!(true))]));
        // adbd forgets every reverse when the device stops.
        std::fs::remove_file(root.join("sdk/platform-tools/reverses")).expect("reboot");
        let list = reverse_call(&mut s, "revo", json!({})).expect("list");
        assert_eq!(list["reverses"], json!([row(8081, 8081, true, json!(false))]));
        reverse_call(&mut s, "revo", json!({"action": "remove", "device_port": 8081})).expect("remove the record");
        assert_eq!(record_of(&mut s, "revo"), None);
        assert!(!adb.calls().iter().any(|c| c.starts_with("reverse --remove")), "nothing on the device to remove");
        std::fs::remove_dir_all(root).ok();
    }

    /// `probe` (#4785) connects through each reverse the device holds, asking again after a close.
    #[test]
    fn port_reverse_probe_says_what_answers_on_the_host() {
        let rows = json!([row(8081, 9091, true, json!(true)), row(3000, 3000, true, json!(false)), row(5037, 5038, false, json!(true))]);
        let asked = std::cell::RefCell::new(Vec::new());
        let mut probed = rows.clone();
        super::probe_reverses(&mut probed, |line| {
            asked.borrow_mut().push(line.split("127.0.0.1 ").nth(1).and_then(|l| l.split(' ').next()).unwrap_or_default().to_owned());
            Ok(format!("\nsimee-probe-exit={}\n", if line.contains("8081") { 124 } else { 0 }))
        })
        .expect("probed");
        assert_eq!(*asked.borrow(), ["8081", "5037", "5037"], "not the one the device lost");
        assert_eq!((&probed[0]["reachable"], probed[0].get("unreachable_reason")), (&json!(true), None));
        assert_eq!(probed[1], rows[1]);
        assert_eq!(probed[2]["reachable"], false);
        assert!(probed[2]["unreachable_reason"].as_str().is_some_and(|w| w.starts_with("closed")), "{probed}");
        let e = super::reverse_request(&json!({"action": "remove", "device_port": 1, "probe": true})).err().expect("remove");
        assert!(e.contains("takes no `probe`"), "{e}");
    }

    /// After a boot the recorded reverses are made again; one that fails says why.
    #[test]
    fn port_reverse_restores_the_record_after_a_reboot() {
        let (mut s, root, adb, _emulator) = session_named("reverse-boot", Emu::Simee, "revb");
        reverse_call(&mut s, "revb", json!({"action": "add", "device_port": 8081})).expect("add");
        reverse_call(&mut s, "revb", json!({"action": "add", "device_port": 4000, "host_port": 4001})).expect("add");
        std::fs::remove_file(root.join("sdk/platform-tools/reverses")).expect("reboot");
        let android = s.android.backend().clone();
        assert_eq!(super::restore_reverses(&android, "revb"), Vec::<String>::new());
        let serial = serial_of(&mut s, "revb");
        assert_eq!(adb.reverses(), [format!("{serial} tcp:4000 tcp:4001"), format!("{serial} tcp:8081 tcp:8081")]);
        adb.reverse_fails();
        let failed = super::restore_reverses(&android, "revb");
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert!(failed[0].starts_with("tcp:4000: adb reverse failed:") && failed[0].contains("closed"), "{failed:?}");
        std::fs::remove_dir_all(root).ok();
    }

    /// An adb refusal leaves the record as it was; ports and actions are checked before adb runs.
    #[test]
    fn port_reverse_refuses_bad_ports_and_actions_and_keeps_the_record_on_an_adb_failure() {
        let (mut s, root, adb, _emulator) = session_named("reverse-bad", Emu::Simee, "revx");
        for (p, want) in [
            (json!({"action": "add"}), "`port_reverse` add needs `device_port` (and `host_port`, which defaults to it)"),
            (json!({"action": "add", "device_port": 0}), "`device_port` must be a TCP port from 1 to 65535, not 0"),
            (json!({"action": "add", "device_port": 70000}), "`device_port` must be a TCP port from 1 to 65535, not 70000"),
            (json!({"action": "add", "device_port": 80, "host_port": "80"}), "`host_port` must be a TCP port from 1 to 65535, not \"80\""),
            (json!({"action": "remove"}), "`port_reverse` remove needs `device_port`"),
            (
                json!({"action": "remove", "device_port": 80, "host_port": 80}),
                "`port_reverse` remove takes `device_port` only: a device port has one mapping",
            ),
            (json!({"device_port": 80}), "`port_reverse` list takes no ports; remove takes `device_port`, add both"),
            (json!({"action": "clear"}), "`action` takes add, list or remove, not `clear`"),
        ] {
            assert_eq!(reverse_call(&mut s, "revx", p.clone()), Err(want.to_owned()), "{p}");
        }
        assert!(!adb.calls().iter().any(|c| c.starts_with("reverse tcp:")), "nothing reached adb");
        adb.reverse_fails();
        let err = reverse_call(&mut s, "revx", json!({"action": "add", "device_port": 8081})).expect_err("closed");
        assert!(err.starts_with("adb reverse failed:"), "{err}");
        assert_eq!(record_of(&mut s, "revx"), None);
        std::fs::remove_dir_all(root).ok();
    }

    /// On a stopped device add only records (made at the next boot), list says so with `active`
    /// null, and deleting the AVD clears the record with its directory.
    #[test]
    fn port_reverse_on_a_stopped_device_records_for_the_next_boot_and_delete_clears_it() {
        let root = sim_core::scratch::Scratch::short("sa-net-reverse-stopped");
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        let id = "system-images;android-36;google_apis;x86_64";
        android.create("stopped", id, None).expect("create");
        let adb = fake_adb(&android);
        let mut s = Session::with_android(android.clone());
        let added = reverse_call(&mut s, "stopped", json!({"action": "add", "device_port": 8081})).expect("add");
        assert_eq!(added["running"], json!(false));
        assert_eq!(added["reverses"], json!([row(8081, 8081, true, Value::Null)]));
        assert!(added["note"].as_str().is_some_and(|n| n.contains("next boot") || n.contains("boots it")), "{added}");
        assert!(adb.calls().is_empty(), "no adb for a stopped device");
        assert_eq!(super::restore_reverses(&android, "stopped").len(), 1, "a stopped device has no adb to restore through");
        android.delete(&android.device("stopped").expect("device")).expect("delete");
        android.create("stopped", id, None).expect("create again");
        let list = reverse_call(&mut s, "stopped", json!({})).expect("list");
        assert_eq!(list, json!({"running": false, "reverses": []}), "the record went with the AVD");
    }

    #[test]
    fn port_reverse_is_android_only_and_its_help_says_why_not_ios() {
        let help = call(&mut Session::default(), "help", &Value::Null).expect("help");
        let r = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == "port_reverse")).cloned().expect("row");
        assert_eq!(r["platforms"], json!(["android"]));
        assert!(r.to_string().contains("shares the Mac's network"), "{r}");
    }
}
