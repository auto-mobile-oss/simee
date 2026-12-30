//! The host operator's one config file (#4280): `simee serve --config /etc/simee/host.toml`. It
//! holds what an operator sets today through flags and environment: namespace (#4243), state
//! directory, socket, console-port range, ceilings (#4244), pools (`pool_set` bodies), goldens to
//! keep ensured, MCP toolsets and policy, and logging. Pure: [`parse`] checks the text and names a
//! bad key or value; [`HostConfig::env`] turns it into the variables the server reads (a flag or
//! variable the caller already set wins); [`HostConfig::pool_set_calls`] turns each pool into the
//! `pool_set` arguments; [`pool_changes`] diffs the declared pools against the ones present, and
//! [`Applied`] remembers what the file declared last time, so only what it stopped naming is undone.
//! Reading the file, `SIGHUP` and applying belong to the front ends.

use crate::broker::liveness;
use crate::lower_memory;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::ops::RangeInclusive;
use std::path::PathBuf;

/// The tables and keys the file knows; anything else is an error naming it.
const TOP: [&str; 18] = [
    "namespace",
    "state_dir",
    "cache_dir",
    "download_dir",
    "run_dir",
    "avd_dir",
    "android_sdk_dir",
    "ios_device_set",
    "xcode_dir",
    "socket",
    "ports",
    "ceilings",
    "pools",
    "goldens",
    "lower_memory",
    "sessions",
    "mcp",
    "logging",
];
const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];

/// One pool, as `pool_set` takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Pool {
    pub name: String,
    pub platform: String,
    pub candidates: Vec<String>,
    /// What the devices the pool creates are (`[pools.requirements]`), as `pool_set` stores them.
    pub requirements: Option<Value>,
    pub warm_min: u32,
    pub max: u32,
    pub idle_ttl_s: Option<u64>,
    pub max_uses: Option<u64>,
    pub reset: Option<String>,
    pub park: Option<bool>,
    pub quarantine_after: Option<u64>,
}

/// The farm's caps (`farm_ceiling`): a host total and one per platform, the vCPUs of the Android
/// devices together, and the boots of a platform in progress at once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ceilings {
    pub total: Option<u32>,
    pub android: Option<u32>,
    pub ios: Option<u32>,
    pub android_vcpus: Option<u32>,
    pub android_boots: Option<u32>,
    pub ios_boots: Option<u32>,
}

/// What `simee mcp` exposes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mcp {
    pub toolsets: Option<Vec<String>>,
    pub read_only: bool,
    /// `host:port` for `mcp --http` (and its `/readyz`).
    pub http: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostConfig {
    pub namespace: Option<String>,
    pub state_dir: Option<PathBuf>,
    /// The other directories simee writes to ([`crate::dirs`]).
    pub cache_dir: Option<PathBuf>,
    pub download_dir: Option<PathBuf>,
    pub run_dir: Option<PathBuf>,
    /// Where devices, the Android SDK and Xcodes are (#5612), under the platform's own variables.
    pub avd_dir: Option<PathBuf>,
    pub android_sdk_dir: Option<PathBuf>,
    pub ios_device_set: Option<PathBuf>,
    pub xcode_dir: Option<PathBuf>,
    pub socket: Option<PathBuf>,
    pub emu_ports: Option<RangeInclusive<u16>>,
    pub ceilings: Ceilings,
    pub pools: Vec<Pool>,
    pub goldens: Vec<String>,
    /// [`lower_memory::ENV`]: `yes`, `no` or `ask`.
    pub lower_memory: Option<lower_memory::Choice>,
    /// `[sessions]` (#5462), as [`liveness::WINDOWS_ENV`] has it.
    pub session_windows: Option<String>,
    pub mcp: Mcp,
    pub log_level: Option<String>,
    pub log_file: Option<PathBuf>,
}

/// What the last apply of a host config declared, kept in `<state dir>/`[`APPLIED`]: a pool or a cap
/// it lists and the file no longer names is removed; one made by hand is left alone. `ready` reads
/// the goldens from here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Applied {
    pub pools: Vec<String>,
    /// The `farm_ceiling` parameters set (`ceiling`, `android`, `android_vcpus`).
    pub ceilings: Vec<String>,
    pub goldens: Vec<String>,
}

/// Where [`Applied`] is kept, under the state directory.
pub const APPLIED: &str = "host/applied.json";

/// What applying a config does to the pools present: set (new or changed) and delete (gone from the file).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoolChanges {
    pub set: Vec<Pool>,
    pub delete: Vec<String>,
}

type R<T> = Result<T, String>;

fn table<'a>(item: &'a toml_edit::Item, path: &str) -> R<&'a dyn toml_edit::TableLike> {
    item.as_table_like().ok_or_else(|| format!("`{path}` must be a table"))
}

fn known(t: &dyn toml_edit::TableLike, path: &str, keys: &[&str]) -> R<()> {
    match t.iter().map(|(k, _)| k).find(|k| !keys.contains(k)) {
        Some(k) => Err(format!(
            "unknown key `{}{k}` (known: {})",
            if path.is_empty() { String::new() } else { format!("{path}.") },
            keys.join(", ")
        )),
        None => Ok(()),
    }
}

fn string(v: &toml_edit::Item, path: &str) -> R<String> {
    match v.as_str() {
        Some(s) if !s.trim().is_empty() => Ok(s.trim().to_owned()),
        _ => Err(format!("`{path}` must be a non-empty string")),
    }
}

fn uint(v: &toml_edit::Item, path: &str) -> R<u64> {
    v.as_integer().and_then(|n| u64::try_from(n).ok()).ok_or_else(|| format!("`{path}` must be a whole number, 0 or more"))
}

fn small(v: &toml_edit::Item, path: &str) -> R<u32> {
    u32::try_from(uint(v, path)?).map_err(|_| format!("`{path}` is too large"))
}

fn boolean(v: &toml_edit::Item, path: &str) -> R<bool> {
    v.as_bool().ok_or_else(|| format!("`{path}` must be true or false"))
}

fn strings(v: &toml_edit::Item, path: &str) -> R<Vec<String>> {
    let a = v.as_array().ok_or_else(|| format!("`{path}` must be an array of strings"))?;
    a.iter()
        .map(|s| {
            s.as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned())
                .ok_or_else(|| format!("`{path}` must be an array of strings"))
        })
        .collect()
}

/// `6000-6511` (or one port) as a range.
pub fn parse_ports(text: &str) -> R<RangeInclusive<u16>> {
    let bad = || format!("`ports.emu` is {text:?}; use `FIRST-LAST` such as \"6000-6511\"");
    let (a, b) = text.split_once('-').unwrap_or((text, text));
    let (a, b): (u16, u16) = (a.trim().parse().map_err(|_| bad())?, b.trim().parse().map_err(|_| bad())?);
    if a == 0 || a > b {
        return Err(bad());
    }
    Ok(a..=b)
}

/// A TOML value as JSON.
fn to_json(v: &toml_edit::Item, path: &str) -> R<Value> {
    if let Some(t) = v.as_table_like() {
        return t.iter().map(|(k, v)| Ok((k.to_owned(), to_json(v, &format!("{path}.{k}"))?))).collect::<R<_>>().map(Value::Object);
    }
    if let Some(a) = v.as_array() {
        return a.iter().map(|v| to_json(&toml_edit::Item::Value(v.clone()), path)).collect::<R<_>>().map(Value::Array);
    }
    let number = v.as_integer().map(|n| json!(n)).or_else(|| v.as_float().map(|n| json!(n)));
    let plain = v.as_str().map(|s| json!(s)).or_else(|| v.as_bool().map(|b| json!(b)));
    plain.or(number).ok_or_else(|| format!("`{path}` must be a string, a number, true or false, an array or a table"))
}

fn pool_name_ok(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn parse_pool(t: &dyn toml_edit::TableLike, i: usize) -> R<Pool> {
    let at = format!("pools[{i}]");
    known(
        t,
        &at,
        &[
            "name",
            "platform",
            "candidates",
            "requirements",
            "warm_min",
            "max",
            "idle_ttl_s",
            "reset",
            "max_uses",
            "park",
            "quarantine_after",
        ],
    )?;
    let get = |k: &str| t.get(k).ok_or_else(|| format!("`{at}.{k}` is required"));
    let name = string(get("name")?, &format!("{at}.name"))?;
    if !pool_name_ok(&name) {
        return Err(format!("`{at}.name` is {name:?}; use lowercase letters, digits, `_` and `-`"));
    }
    let requirements = t.get("requirements").map(|v| to_json(v, &format!("{at}.requirements"))).transpose()?;
    // `requirements` names the platform too.
    let platform = match requirements.as_ref().and_then(|r| r["platform"].as_str()) {
        Some(p) if t.get("platform").is_none() => p.to_owned(),
        _ => string(get("platform")?, &format!("{at}.platform"))?,
    };
    if platform != "android" && platform != "ios" {
        return Err(format!("`{at}.platform` is {platform:?}; use android or ios"));
    }
    let candidates = t.get("candidates").map(|v| strings(v, &format!("{at}.candidates"))).transpose()?.unwrap_or_default();
    if let Some(dup) = candidates.iter().enumerate().find(|(n, c)| candidates[..*n].contains(c)) {
        return Err(format!("`{at}.candidates` lists {:?} twice", dup.1));
    }
    let warm_min = t.get("warm_min").map(|v| small(v, &format!("{at}.warm_min"))).transpose()?.unwrap_or(0);
    let max = small(get("max")?, &format!("{at}.max"))?;
    if max < warm_min {
        return Err(format!("`{at}.max` ({max}) is below `{at}.warm_min` ({warm_min})"));
    }
    let positive = |k: &str| -> R<Option<u64>> {
        let n = t.get(k).map(|v| uint(v, &format!("{at}.{k}"))).transpose()?;
        if n == Some(0) { Err(format!("`{at}.{k}` must be above 0")) } else { Ok(n) }
    };
    Ok(Pool {
        name,
        platform,
        candidates,
        requirements,
        warm_min,
        max,
        idle_ttl_s: positive("idle_ttl_s")?,
        max_uses: t.get("max_uses").map(|v| uint(v, &format!("{at}.max_uses"))).transpose()?,
        reset: t.get("reset").map(|v| string(v, &format!("{at}.reset"))).transpose()?,
        park: t.get("park").map(|v| boolean(v, &format!("{at}.park"))).transpose()?,
        quarantine_after: positive("quarantine_after")?,
    })
}

/// Reads a host config. An unknown key, a wrong type, a duplicate pool name or a pool `pool_set`
/// would refuse is an error that names it, so a typo is never silently ignored.
pub fn parse(text: &str) -> R<HostConfig> {
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("the host config isn't valid TOML: {e}"))?;
    known(doc.as_table(), "", &TOP)?;
    let mut c = HostConfig::default();
    let item = |k: &str| doc.get(k);
    if let Some(v) = item("namespace") {
        let n = string(v, "namespace")?;
        crate::namespace::check_name(&n)?;
        c.namespace = Some(n);
    }
    let dir = |k: &str| Ok::<_, String>(item(k).map(|v| string(v, k)).transpose()?.map(PathBuf::from));
    c.state_dir = dir("state_dir")?;
    c.cache_dir = dir("cache_dir")?;
    c.download_dir = dir("download_dir")?;
    c.run_dir = dir("run_dir")?;
    c.avd_dir = dir("avd_dir")?;
    c.android_sdk_dir = dir("android_sdk_dir")?;
    c.ios_device_set = dir("ios_device_set")?;
    c.xcode_dir = dir("xcode_dir")?;
    c.socket = item("socket").map(|v| string(v, "socket")).transpose()?.map(PathBuf::from);
    if let Some(v) = item("ports") {
        let t = table(v, "ports")?;
        known(t, "ports", &["emu"])?;
        c.emu_ports = t.get("emu").map(|v| string(v, "ports.emu").and_then(|s| parse_ports(&s))).transpose()?;
    }
    if let Some(v) = item("ceilings") {
        let t = table(v, "ceilings")?;
        known(t, "ceilings", &["total", "android", "ios", "android_vcpus", "android_boots", "ios_boots"])?;
        let n = |k: &str| t.get(k).map(|v| small(v, &format!("ceilings.{k}"))).transpose();
        c.ceilings = Ceilings {
            total: n("total")?,
            android: n("android")?,
            ios: n("ios")?,
            android_vcpus: n("android_vcpus")?,
            android_boots: n("android_boots")?,
            ios_boots: n("ios_boots")?,
        };
    }
    if let Some(v) = item("pools") {
        let a = v.as_array_of_tables().ok_or("`pools` must be an array of tables: [[pools]]")?;
        for (i, t) in a.iter().enumerate() {
            let mut p = parse_pool(t, i)?;
            let (stored, _) =
                crate::broker::pool_state::PoolConfig::render(&p.name, &pool_settings(&p)).map_err(|e| format!("`pools[{i}]`: {e}"))?;
            p.requirements = stored.requirements.map(|r| json!(r));
            if c.pools.iter().any(|q| q.name == p.name) {
                return Err(format!("`pools[{i}].name` {:?} is declared twice", p.name));
            }
            c.pools.push(p);
        }
    }
    if let Some(v) = item("goldens") {
        c.goldens = strings(v, "goldens")?;
    }
    if let Some(v) = item("lower_memory") {
        c.lower_memory = lower_memory::choice("`lower_memory`", Some(&string(v, "lower_memory")?))?;
    }
    if let Some(v) = item("sessions") {
        let t = table(v, "sessions")?;
        known(t, "sessions", &liveness::WINDOW_KEYS)?;
        let set: Vec<String> = t.iter().map(|(k, v)| Ok(format!("{k}={}", uint(v, &format!("sessions.{k}"))?))).collect::<R<_>>()?;
        let set = set.join(",");
        liveness::Windows::parse(&set).map_err(|e| format!("`sessions`: {e}"))?;
        c.session_windows = Some(set).filter(|s| !s.is_empty());
    }
    if let Some(v) = item("mcp") {
        let t = table(v, "mcp")?;
        known(t, "mcp", &["toolsets", "read_only", "http"])?;
        c.mcp = Mcp {
            toolsets: t.get("toolsets").map(|v| strings(v, "mcp.toolsets")).transpose()?,
            read_only: t.get("read_only").map(|v| boolean(v, "mcp.read_only")).transpose()?.unwrap_or(false),
            http: t.get("http").map(|v| string(v, "mcp.http")).transpose()?,
        };
    }
    if let Some(v) = item("logging") {
        let t = table(v, "logging")?;
        known(t, "logging", &["level", "file"])?;
        if let Some(v) = t.get("level") {
            let l = string(v, "logging.level")?;
            if !LEVELS.contains(&l.as_str()) {
                return Err(format!("`logging.level` is {l:?}; use one of {}", LEVELS.join(", ")));
            }
            c.log_level = Some(l);
        }
        c.log_file = t.get("file").map(|v| string(v, "logging.file")).transpose()?.map(PathBuf::from);
    }
    Ok(c)
}

impl HostConfig {
    /// The variables the file sets, each only where `is_set` says a flag or the environment already did.
    pub fn env(&self, is_set: impl Fn(&str) -> bool) -> Vec<(&'static str, OsString)> {
        let mut all: Vec<(&'static str, OsString)> = Vec::new();
        if let Some(n) = &self.namespace {
            all.push((crate::namespace::ENV, n.into()));
        }
        if let Some(p) = &self.socket {
            all.push(("SIMEE_SOCKET", p.clone().into_os_string()));
        }
        for (key, dir) in [
            ("SIMEE_STATE_DIR", &self.state_dir),
            (crate::dirs::CACHE_ENV, &self.cache_dir),
            (crate::dirs::DOWNLOAD_ENV, &self.download_dir),
            (crate::dirs::RUN_ENV, &self.run_dir),
            (crate::device::DEVICE_SET_ENV, &self.ios_device_set),
            (crate::dirs::XCODE_ENV, &self.xcode_dir),
        ] {
            if let Some(p) = dir {
                all.push((key, p.clone().into_os_string()));
            }
        }
        // As the platform's variables, all of which win over the file, whichever one is set.
        if let Some(p) = self.avd_dir.as_ref().filter(|_| !["ANDROID_EMULATOR_HOME", "ANDROID_USER_HOME"].iter().any(|k| is_set(k))) {
            all.push(("ANDROID_AVD_HOME", p.clone().into_os_string()));
        }
        let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"];
        if let Some(p) = self.android_sdk_dir.as_ref().filter(|_| !sdk.iter().any(|k| is_set(k))) {
            all.extend(sdk.map(|k| (k, p.clone().into_os_string())));
        }
        if let Some(r) = &self.emu_ports {
            all.push(("SIMEE_EMU_PORTS", format!("{}-{}", r.start(), r.end()).into()));
        }
        if let Some(c) = self.lower_memory {
            all.push((lower_memory::ENV, c.name().into()));
        }
        if let Some(w) = &self.session_windows {
            all.push((liveness::WINDOWS_ENV, w.into()));
        }
        if let Some(t) = self.mcp.toolsets.as_ref().filter(|t| !t.is_empty()) {
            all.push(("SIMEE_MCP_TOOLSETS", t.join(",").into()));
        }
        if let Some(l) = &self.log_level {
            all.push((crate::serve_log::LEVEL_ENV, l.into()));
        }
        all.into_iter().filter(|(k, _)| !is_set(k)).collect()
    }

    /// The `farm_ceiling` arguments the file declares, `None` when it declares no cap.
    pub fn farm_ceiling_args(&self) -> Option<Value> {
        let c = &self.ceilings;
        let mut o = serde_json::Map::new();
        for (k, v) in [
            ("ceiling", c.total),
            ("android", c.android),
            ("ios", c.ios),
            ("android_vcpus", c.android_vcpus),
            ("android_boots", c.android_boots),
            ("ios_boots", c.ios_boots),
        ] {
            if let Some(v) = v {
                o.insert(k.into(), json!(v));
            }
        }
        (!o.is_empty()).then_some(Value::Object(o))
    }

    /// [`HostConfig::farm_ceiling_args`] with 0 (no cap) for each cap `was` set that the file no
    /// longer names; `None` when there is nothing to set.
    pub fn ceiling_changes(&self, was: &Applied) -> Option<Value> {
        let mut args = self.farm_ceiling_args().unwrap_or_else(|| json!({}));
        for k in &was.ceilings {
            if args.get(k).is_none() {
                args[k] = json!(0);
            }
        }
        args.as_object().is_some_and(|o| !o.is_empty()).then_some(args)
    }

    /// The settings that differ from `running`'s and that a running server can't take: they hold
    /// from its next start.
    pub fn restart_changes(&self, running: &HostConfig) -> Vec<&'static str> {
        [
            ("namespace", self.namespace != running.namespace),
            ("state_dir", self.state_dir != running.state_dir),
            ("cache_dir", self.cache_dir != running.cache_dir),
            ("download_dir", self.download_dir != running.download_dir),
            ("run_dir", self.run_dir != running.run_dir),
            ("avd_dir", self.avd_dir != running.avd_dir),
            ("android_sdk_dir", self.android_sdk_dir != running.android_sdk_dir),
            ("ios_device_set", self.ios_device_set != running.ios_device_set),
            ("xcode_dir", self.xcode_dir != running.xcode_dir),
            ("socket", self.socket != running.socket),
            ("ports.emu", self.emu_ports != running.emu_ports),
            ("lower_memory", self.lower_memory != running.lower_memory),
            ("sessions", self.session_windows != running.session_windows),
            ("mcp.toolsets", self.mcp.toolsets != running.mcp.toolsets),
            ("mcp.read_only", self.mcp.read_only != running.mcp.read_only),
            ("mcp.http", self.mcp.http != running.mcp.http),
            ("logging.level", self.log_level != running.log_level),
            ("logging.file", self.log_file != running.log_file),
        ]
        .into_iter()
        .filter_map(|(k, changed)| changed.then_some(k))
        .collect()
    }

    /// One `pool_set` argument object per pool, unset options left out so `pool_set`'s defaults fill in.
    pub fn pool_set_calls(&self) -> Vec<Value> {
        self.pools.iter().map(pool_args).collect()
    }
}

/// [`pool_args`] without the name: what `pool_set` checks as the pool's settings.
fn pool_settings(p: &Pool) -> Value {
    let mut v = pool_args(p);
    if let Some(o) = v.as_object_mut() {
        o.remove("name");
    }
    v
}

/// The `pool_set` arguments of one pool.
pub fn pool_args(p: &Pool) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("name".into(), json!(p.name));
    o.insert("platform".into(), json!(p.platform));
    o.insert("candidates".into(), json!(p.candidates));
    o.insert("warm_min".into(), json!(p.warm_min));
    o.insert("max".into(), json!(p.max));
    for (k, v) in [("idle_ttl_s", p.idle_ttl_s), ("max_uses", p.max_uses), ("quarantine_after", p.quarantine_after)] {
        if let Some(v) = v {
            o.insert(k.into(), json!(v));
        }
    }
    if let Some(v) = &p.requirements {
        o.insert("requirements".into(), v.clone());
    }
    if let Some(v) = &p.reset {
        o.insert("reset".into(), json!(v));
    }
    if let Some(v) = p.park {
        o.insert("park".into(), json!(v));
    }
    Value::Object(o)
}

/// What to do to the pools `present` (name and its `pool_set` arguments as stored, defaults filled)
/// so they match `declared`: a pool is set when it's new or any declared option differs from the
/// stored one (an option the file leaves unset matches whatever is stored, but `requirements`: a
/// pool the file gives none creates no more devices), and deleted when the
/// file no longer names it. The caller's `pool_delete` refuses a pool with an assigned member, and
/// no leased device is touched here.
pub fn pool_changes(declared: &[Pool], present: &[(String, Value)]) -> PoolChanges {
    let mut out = PoolChanges::default();
    for p in declared {
        let want = pool_args(p);
        let same = present.iter().find(|(n, _)| *n == p.name).is_some_and(|(_, have)| {
            p.requirements.is_some() == have.get("requirements").is_some_and(|r| !r.is_null())
                && want.as_object().is_some_and(|w| w.iter().all(|(k, v)| k == "name" || have.get(k) == Some(v)))
        });
        if !same {
            out.set.push(p.clone());
        }
    }
    out.delete = present.iter().filter(|(n, _)| !declared.iter().any(|p| &p.name == n)).map(|(n, _)| n.clone()).collect();
    out
}

#[cfg(test)]
#[path = "host_config_tests.rs"]
mod tests;
