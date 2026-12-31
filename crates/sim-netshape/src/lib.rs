//! No-root network shaping for simulator apps.
//!
//! Simulator apps are host processes, so a dylib inserted with `DYLD_INSERT_LIBRARIES` runs inside
//! them. `native/netshape.c` interposes the socket calls (including the batch calls Network.framework
//! uses) and applies a [`Profile`] read from a file it re-reads whenever the file changes. This
//! module builds that dylib with Xcode's simulator toolchain (once per source version, cached),
//! writes profiles, and returns the environment a launch needs.
//!
//! Scope: app-level shaping of sockets to non-loopback peers. Traffic made for the app by system
//! daemons (background `URLSession` transfers in `nsurlsessiond`) is not covered unless those
//! daemons are injected too.

pub mod breakpoint;
pub mod capture;
pub mod flowpage;
pub mod flowstats;
pub mod h1;
pub mod h2;
pub mod har;
pub mod hpack;
#[cfg(feature = "inspect")]
pub mod inspect;
#[cfg(feature = "inspect")]
mod mitm;
pub mod mock;
mod mock_h1;
#[cfg(feature = "inspect")]
mod mock_h2;
mod plain;
pub mod proxy;
pub mod replay;
pub mod ws;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// The shaper's C source, compiled on demand.
pub const SOURCE: &str = include_str!("../native/netshape.c");
/// What builds [`SOURCE`], which it includes by the name `netshape.c`, as `host_app`'s shaper in its process on this host
/// (`emu-hostart`).
pub const HOST_SOURCE: &str = include_str!("../native/netshape_host.c");
/// A link stub for the runtime's private libdns_services (the resolver the shaper hooks).
pub const DNS_SERVICES_TBD: &str = include_str!("../native/libdns_services.tbd");
/// The in-device proxy tool's source (sets the device's proxy in its own `configd_sim`).
pub const SCPROXY_SOURCE: &str = include_str!("../native/scproxy.m");

/// The simulator SDK an in-device program is built for: a program built for one platform's
/// simulator doesn't start in another's (dyld refuses its `dyld_sim`). The shaper and the proxy tool
/// run on iOS and tvOS ([`Sdk::for_runtime`]); the accessibility helper and the SwiftUI tracer on all
/// four ([`Sdk::for_helper`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sdk {
    /// iPhone and iPad simulators.
    Ios,
    /// Apple TV simulators.
    Tvos,
    /// Apple Watch simulators.
    Watchos,
    /// Apple Vision Pro simulators.
    Xros,
}

impl Sdk {
    /// The SDK for a runtime identifier (`com.apple.CoreSimulator.SimRuntime.tvOS-26-5`), or why
    /// there is none.
    pub fn for_runtime(runtime_id: &str) -> Result<Self, String> {
        let name = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
        if name.starts_with("iOS-") {
            Ok(Self::Ios)
        } else if name.starts_with("tvOS-") {
            Ok(Self::Tvos)
        } else {
            Err(format!("network shaping runs on iOS, iPadOS and tvOS devices; `{runtime_id}` isn't one"))
        }
    }

    /// The SDK the accessibility helper and the SwiftUI tracer are built with for a runtime
    /// identifier, any Apple platform's (#2522, #740), or why there is none.
    pub fn for_helper(runtime_id: &str) -> Result<Self, String> {
        let name = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
        match name.split('-').next() {
            Some("iOS") => Ok(Self::Ios),
            Some("tvOS") => Ok(Self::Tvos),
            Some("watchOS") => Ok(Self::Watchos),
            Some("xrOS") => Ok(Self::Xros),
            _ => Err(format!("no simulator SDK is known for `{runtime_id}`")),
        }
    }

    fn sdk(self) -> &'static str {
        match self {
            Self::Ios => "iphonesimulator",
            Self::Tvos => "appletvsimulator",
            Self::Watchos => "watchsimulator",
            Self::Xros => "xrsimulator",
        }
    }

    fn target(self) -> &'static str {
        match self {
            Self::Ios => "arm64-apple-ios15.0-simulator",
            Self::Tvos => "arm64-apple-tvos15.0-simulator",
            Self::Watchos => "arm64-apple-watchos9.0-simulator",
            Self::Xros => "arm64-apple-xros1.0-simulator",
        }
    }

    /// Cached products' name suffix: none for iOS, so its paths stay what they were.
    fn suffix(self) -> &'static str {
        match self {
            Self::Ios => "",
            Self::Tvos => "-tvos",
            Self::Watchos => "-watchos",
            Self::Xros => "-xros",
        }
    }

    /// The link stub for this SDK's simulator platform.
    fn dns_services_tbd(self) -> String {
        match self {
            Self::Ios => DNS_SERVICES_TBD.to_owned(),
            Self::Tvos => DNS_SERVICES_TBD.replace("-ios-simulator", "-tvos-simulator"),
            Self::Watchos => DNS_SERVICES_TBD.replace("-ios-simulator", "-watchos-simulator"),
            Self::Xros => DNS_SERVICES_TBD.replace("-ios-simulator", "-xros-simulator"),
        }
    }
}

/// A network profile. Zero means "no limit" for every field.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// The one app (and its extensions) it shapes; `None` for the whole device. Only the injected
    /// shaper can tell apps apart, so no proxy goes with it (#4969).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// Refuse every new remote connection (`ENETUNREACH`) and end the TCP streams already open
    /// (`ECONNRESET`).
    pub offline: bool,
    /// Added round-trip latency, applied to the handshake and to each request/response turnaround.
    pub latency_ms: u32,
    /// Download and upload bandwidth in kilobits per second.
    pub down_kbps: u32,
    pub up_kbps: u32,
    /// The injected shaper, TCP: percent chance that a new connection waits a retransmission, and that
    /// a read or write stalls for one; UDP: percent of datagrams dropped. The proxy: percent of new
    /// connections that stall and close.
    pub loss_pct: u32,
    /// When non-zero, shaped sockets bind to source ports `[port_base, port_base + port_count)`
    /// (default count 1000), so a host pf/dummynet rule can shape exactly these flows.
    pub port_base: u16,
    pub port_count: u16,
    /// Per-host overrides, first match wins.
    pub rules: Vec<Rule>,
    /// Calls the injected shaper fails (#4769).
    #[serde(skip)]
    pub fail: Option<ProfileFail>,
}

/// A [`Fail`](sim_core::net_fail::Fail) as a profile keeps it: from when, on the wall clock every
/// process of the device shares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileFail {
    pub what: sim_core::net_fail::Fail,
    /// When it was set, in Unix milliseconds: what tells it from the one before it.
    pub since_ms: u64,
}

impl ProfileFail {
    /// When it ends, in Unix milliseconds; 0 for never.
    fn until_ms(&self) -> u64 {
        self.what.duration_s.map_or(0, |s| self.since_ms + s * 1000)
    }

    fn from_conf(rest: &str) -> Option<ProfileFail> {
        let [kind, host, limit, until, since] = rest.split_whitespace().collect::<Vec<_>>()[..] else { return None };
        let (until, since_ms): (u64, u64) = (until.parse().ok()?, since.parse().ok()?);
        let seconds = (until.saturating_sub(since_ms) / 1000).to_string();
        Some(ProfileFail { what: sim_core::net_fail::Fail::from_words(&[kind, host, limit, &seconds]).ok()?, since_ms })
    }
}

/// The largest `loss_pct`.
pub const MAX_LOSS_PCT: u32 = 100;

/// `loss_pct` is a percentage: 0 to 100.
pub fn check_loss(loss_pct: u32) -> Result<(), String> {
    if loss_pct > MAX_LOSS_PCT { Err(format!("`loss_pct` {loss_pct} is out of range; it takes 0 to {MAX_LOSS_PCT}")) } else { Ok(()) }
}

/// A per-host override. `pattern` is a hostname suffix (`example.com` also matches
/// `api.example.com`), an address or CIDR (`10.0.0.0/8`, `2001:db8::/32`), or `*`. Unset fields keep
/// the base profile's values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub pattern: String,
    pub offline: Option<bool>,
    pub latency_ms: Option<u32>,
    pub down_kbps: Option<u32>,
    pub up_kbps: Option<u32>,
    pub loss_pct: Option<u32>,
}

impl Rule {
    /// Refuses a rule that names no host or an out-of-range value (`loss_pct` is a percentage).
    pub fn check(&self) -> Result<(), String> {
        if self.pattern.trim().is_empty() {
            return Err("a rule needs a `pattern` (a host suffix, an address or CIDR, or `*`)".into());
        }
        check_loss(self.loss_pct.unwrap_or(0))
    }

    /// Whether this rule applies to `host` (a name or an address literal).
    pub fn matches(&self, host: &str) -> bool {
        let pat = self.pattern.trim();
        if pat == "*" {
            return true;
        }
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(addr) = host.parse::<std::net::IpAddr>() {
            return cidr_match(addr, pat);
        }
        let (h, p) = (host.to_ascii_lowercase(), pat.to_ascii_lowercase());
        h == p || h.ends_with(&format!(".{p}"))
    }
}

fn cidr_match(addr: std::net::IpAddr, pattern: &str) -> bool {
    let (net, bits) = pattern.split_once('/').map_or((pattern, None), |(n, b)| (n, b.parse::<u32>().ok()));
    let Ok(net) = net.parse::<std::net::IpAddr>() else { return false };
    let (a, n, width) = match (addr, net) {
        (std::net::IpAddr::V4(a), std::net::IpAddr::V4(n)) => (u128::from(u32::from(a)), u128::from(u32::from(n)), 32),
        (std::net::IpAddr::V6(a), std::net::IpAddr::V6(n)) => (u128::from(a), u128::from(n), 128),
        _ => return false,
    };
    let bits = bits.unwrap_or(width).min(width);
    if bits == 0 {
        return true;
    }
    let shift = width - bits;
    (a >> shift) == (n >> shift)
}

impl Profile {
    /// Named presets, similar to the host's Network Link Conditioner profiles.
    pub fn preset(name: &str) -> Option<Self> {
        let p = |latency_ms, down_kbps, up_kbps, loss_pct| Profile { latency_ms, down_kbps, up_kbps, loss_pct, ..Profile::default() };
        Some(match name {
            "none" | "wifi" => Profile::default(),
            "offline" => Profile { offline: true, ..Profile::default() },
            "3g" => p(200, 780, 330, 0),
            "edge" => p(400, 240, 200, 0),
            "lte" => p(50, 12_000, 4_000, 0),
            "lossy" => p(100, 2_000, 1_000, 10),
            "very-bad" => p(500, 1_000, 1_000, 10),
            _ => return None,
        })
    }

    /// The upload (`up`) or download rate limit for `host` in kbit/s (0 = none), without building
    /// its whole profile.
    pub fn rate_kbps(&self, host: &str, up: bool) -> u32 {
        let rule = self.rules.iter().find(|r| r.matches(host));
        if up { rule.and_then(|r| r.up_kbps).unwrap_or(self.up_kbps) } else { rule.and_then(|r| r.down_kbps).unwrap_or(self.down_kbps) }
    }

    /// Whether `host` is offline, without building its whole profile.
    pub fn offline_for(&self, host: &str) -> bool {
        self.rules.iter().find(|r| r.matches(host)).and_then(|r| r.offline).unwrap_or(self.offline)
    }

    /// The profile in effect for connections to `host`.
    pub fn for_host(&self, host: &str) -> Profile {
        let mut p = self.clone();
        if let Some(r) = self.rules.iter().find(|r| r.matches(host)) {
            p.offline = r.offline.unwrap_or(p.offline);
            p.latency_ms = r.latency_ms.unwrap_or(p.latency_ms);
            p.down_kbps = r.down_kbps.unwrap_or(p.down_kbps);
            p.up_kbps = r.up_kbps.unwrap_or(p.up_kbps);
            p.loss_pct = r.loss_pct.unwrap_or(p.loss_pct);
        }
        p
    }

    /// The `key=value` file format the shaper reads.
    pub fn to_conf(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "offline={}", u8::from(self.offline));
        let _ = writeln!(s, "latency_ms={}", self.latency_ms);
        let _ = writeln!(s, "down_kbps={}", self.down_kbps);
        let _ = writeln!(s, "up_kbps={}", self.up_kbps);
        let _ = writeln!(s, "loss_pct={}", self.loss_pct.min(100));
        let _ = writeln!(s, "port_base={}", self.port_base);
        let _ = writeln!(s, "port_count={}", self.port_count);
        if let Some(f) = &self.fail {
            let host = f.what.host.as_deref().unwrap_or("*");
            let _ = writeln!(s, "fail {} {host} {} {} {}", f.what.kind.as_str(), f.what.limit.unwrap_or(0), f.until_ms(), f.since_ms);
        }
        for r in &self.rules {
            if r.pattern.trim().is_empty() || r.pattern.contains(char::is_whitespace) {
                continue;
            }
            let _ = write!(s, "rule {}", r.pattern);
            if let Some(v) = r.offline {
                let _ = write!(s, " offline={}", u8::from(v));
            }
            for (k, v) in [("latency_ms", r.latency_ms), ("down_kbps", r.down_kbps), ("up_kbps", r.up_kbps), ("loss_pct", r.loss_pct)] {
                if let Some(v) = v {
                    let _ = write!(s, " {k}={v}");
                }
            }
            s.push('\n');
        }
        // A shaper from before #4969 ignores a line it doesn't know, rather than shape every app.
        match &self.bundle_id {
            Some(app) => s.lines().map(|l| format!("app {app} {l}\n")).collect(),
            None => s,
        }
    }

    /// Refuses a profile with an out-of-range value, or a rule without a pattern.
    pub fn check(&self) -> Result<(), String> {
        check_loss(self.loss_pct)?;
        self.rules.iter().enumerate().try_for_each(|(i, r)| r.check().map_err(|e| format!("rules[{i}]: {e}")))
    }

    /// Parses the file format back (unknown keys ignored).
    pub fn from_conf(text: &str) -> Self {
        let mut p = Profile::default();
        for mut line in text.lines() {
            if let Some((app, rest)) = line.strip_prefix("app ").and_then(|l| l.split_once(' ')) {
                p.bundle_id = Some(app.to_owned());
                line = rest;
            }
            if let Some(rest) = line.strip_prefix("fail ") {
                p.fail = ProfileFail::from_conf(rest);
                continue;
            }
            if let Some(rest) = line.strip_prefix("rule ") {
                let mut parts = rest.split_whitespace();
                let Some(pattern) = parts.next() else { continue };
                let mut r = Rule { pattern: pattern.to_owned(), ..Rule::default() };
                for kv in parts {
                    let Some((k, v)) = kv.split_once('=') else { continue };
                    let v: Option<u32> = v.parse().ok();
                    match k {
                        "offline" => r.offline = v.map(|x| x != 0),
                        "latency_ms" => r.latency_ms = v,
                        "down_kbps" => r.down_kbps = v,
                        "up_kbps" => r.up_kbps = v,
                        "loss_pct" => r.loss_pct = v,
                        _ => {}
                    }
                }
                p.rules.push(r);
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v: u32 = v.trim().parse().unwrap_or(0);
            match k.trim() {
                "offline" => p.offline = v != 0,
                "latency_ms" => p.latency_ms = v,
                "down_kbps" => p.down_kbps = v,
                "up_kbps" => p.up_kbps = v,
                "loss_pct" => p.loss_pct = v,
                "port_base" => p.port_base = u16::try_from(v).unwrap_or(0),
                "port_count" => p.port_count = u16::try_from(v).unwrap_or(0),
                _ => {}
            }
        }
        p
    }
}

/// Where simee keeps the built dylib and per-device profiles.
pub fn cache_dir() -> PathBuf {
    sim_core::dirs::cache_subdir("netshape")
}

/// Where per-device profiles live: `netshape/` under simee's state directory (`SIMEE_STATE_DIR`
/// honored), else the cache directory when the host has no state directory.
pub fn profiles_dir() -> PathBuf {
    sim_core::state_dir::state_dir().map_or_else(cache_dir, |d| d.join("netshape"))
}

/// The Darwin notification that makes a simulator's processes look at their network path again. Posted
/// in a device just taken offline; the injected shaper itself posts it once the path is back (#5005).
pub const NETWORK_CHANGED: &str = "com.apple.system.SystemConfiguration.nwi";

/// The profile file for a device.
pub fn profile_path(udid: &str) -> PathBuf {
    profiles_dir().join(format!("{udid}.conf"))
}

/// Removes a device's profile (and the one an older simee wrote in the cache directory); a file
/// that isn't there is fine.
pub fn remove_profile(udid: &str) -> Result<(), String> {
    for path in [profile_path(udid), cache_dir().join(format!("{udid}.conf")), hits_path(udid)] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(())
}

/// Writes a device's profile; running injected apps pick it up within a quarter second.
pub fn write_profile(udid: &str, profile: &Profile) -> Result<PathBuf, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = profile_path(udid);
    std::fs::create_dir_all(profiles_dir()).map_err(|e| e.to_string())?;
    // A name of this write's own: two writers of one profile at once each rename a whole file.
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{n}", std::process::id()));
    std::fs::write(&tmp, profile.to_conf()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Where the shaper counts the calls a profile's `fail` failed: a byte each.
fn hits_path(udid: &str) -> PathBuf {
    profiles_dir().join(format!("{udid}.conf.hits"))
}

/// Starts a device's count of failed calls again: for a `fail` just set.
pub fn reset_hits(udid: &str) -> Result<(), String> {
    let path = hits_path(udid);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// How a profile's `fail` stands: the calls it failed, and whether it is over at `now_ms`.
pub fn fail_report(udid: &str, fail: &ProfileFail, now_ms: u64) -> sim_core::net_fail::Report {
    let calls = std::fs::metadata(hits_path(udid)).map_or(0, |m| m.len());
    let (until, limit) = (fail.until_ms(), fail.what.limit);
    sim_core::net_fail::Report {
        fail: fail.what.clone(),
        // The shaper counts a call before it knows it is past the limit.
        hits: limit.map_or(calls, |l| calls.min(l)),
        ended: (until > 0 && now_ms >= until) || limit.is_some_and(|l| calls >= l),
    }
}

/// Reads a device's current profile (default when none was written).
pub fn read_profile(udid: &str) -> Profile {
    std::fs::read_to_string(profile_path(udid)).map(|t| Profile::from_conf(&t)).unwrap_or_default()
}

/// FNV-1a, 64 bits: what names a cached build after its source.
pub fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Builds `source` for `sdk`'s simulator once per source version and returns the cached product. One
/// that came with simee already built is used first ([`sim_apple_tooling::prebuilt`]).
fn build(sdk: Sdk, name: &str, ext: &str, source: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let dir = cache_dir();
    let name = format!("{name}{}", sdk.suffix());
    let out = dir.join(format!("{name}-{:016x}{ext}", fnv1a(source)));
    if out.is_file() {
        return Ok(out);
    }
    if sim_apple_tooling::prebuilt::take(&out) {
        return Ok(out);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let src_ext = if flags.contains(&"-fobjc-arc") { "m" } else { "c" };
    let src = dir.join(format!("{name}.{src_ext}"));
    std::fs::write(&src, source).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{name}.building"));
    run(sim_apple_tooling::xcode_host::xcrun()
        .args(["--sdk", sdk.sdk(), "clang", "-target", sdk.target(), "-O2"])
        .args(flags)
        .args(name_flags(&out))
        .arg("-o")
        .arg(&tmp)
        .arg(&src))?;
    run(Command::new("/usr/bin/codesign").args(["-fs", "-"]).arg(&tmp))?;
    std::fs::rename(&tmp, &out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The linker options that name a library for itself (none for a program): `@rpath/<file>`, or it would carry the
/// building machine's path, which package managers rewrite in the signed file. The free space is for one that does.
fn name_flags(out: &Path) -> Vec<String> {
    match out.file_name().and_then(|f| f.to_str()).filter(|f| f.ends_with(".dylib")) {
        Some(file) => vec!["-install_name".into(), format!("@rpath/{file}"), "-Wl,-headerpad_max_install_names".into()],
        None => Vec::new(),
    }
}

/// The variable that names the shaper's profile file in an injected process.
pub const PROFILE_ENV: &str = "SIMEE_NETSHAPE";

/// The shaper's builds in a `DYLD_INSERT_LIBRARIES` (`netshape-<source hash>.dylib`, [`dylib`]).
pub const DYLIB: sim_core::dyld::Owned<'static> = sim_core::dyld::Owned::Build { prefix: "netshape-", suffix: ".dylib" };

/// Builds (or reuses) the shaper dylib for `sdk`'s simulator and returns its path.
pub fn dylib(sdk: Sdk) -> Result<PathBuf, String> {
    // The resolver hook binds to libdns_services, which lives in the simulator runtime, not the SDK:
    // link against a stub that names its two symbols. Weakly: iOS 18 runtimes don't have it, and a
    // missing library would stop every injected process from launching.
    std::fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
    let stub = sdk.dns_services_tbd();
    let tbd = cache_dir().join(format!("libdns_services{}.tbd", sdk.suffix()));
    std::fs::write(&tbd, &stub).map_err(|e| e.to_string())?;
    let weak = format!("-Wl,-weak_library,{}", tbd.display());
    build(
        sdk,
        "netshape",
        ".dylib",
        &format!("{SOURCE}// link: {} weak\n", fnv1a(&stub)),
        &["-dynamiclib", "-framework", "Network", "-framework", "SystemConfiguration", &weak],
    )
}

/// Whether `scproxy get`'s output is a proxy simee set (`scproxy set`): this host, with one port for
/// HTTP, HTTPS and SOCKS alike, which another tool's proxy doesn't have.
pub fn is_simee_proxy(get: &str) -> bool {
    let value = |key: &str| {
        let line = get.lines().map(str::trim).find_map(|l| l.strip_prefix(key)?.trim_start().strip_prefix('='))?;
        Some(line.trim().trim_end_matches(';').trim_matches('"'))
    };
    let port = value("HTTPPort");
    port.is_some()
        && ["HTTPSPort", "SOCKSPort"].iter().all(|k| value(k) == port)
        && ["HTTPProxy", "HTTPSProxy", "SOCKSProxy"].iter().all(|k| value(k) == Some("127.0.0.1"))
}

/// Builds (or reuses) the in-device proxy tool for `sdk`'s simulator. Run it inside a device with
/// `set <host> <port>`, `clear` or `get`.
pub fn scproxy_tool(sdk: Sdk) -> Result<PathBuf, String> {
    build(sdk, "scproxy", "", SCPROXY_SOURCE, &["-fobjc-arc", "-framework", "Foundation", "-framework", "CFNetwork"])
}

/// Builds (or reuses) another of simee's in-device Objective-C programs for `sdk`'s simulator,
/// cached beside the shaper (once per `source`: put anything else the build depends on in it), and
/// returns its path. `flags` are clang's: frameworks and linker options.
pub fn objc_tool(sdk: Sdk, name: &str, source: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let flags: Vec<&str> = std::iter::once("-fobjc-arc").chain(flags.iter().copied()).collect();
    build(sdk, name, "", source, &flags)
}

/// [`objc_tool`] with `entitlements` (a property list) linked into `__TEXT,__entitlements`, where a
/// simulator reads them. They are part of the build: other ones make another tool.
pub fn entitled_tool(sdk: Sdk, name: &str, source: &str, entitlements: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let dir = cache_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let plist = dir.join(format!("{name}.entitlements"));
    std::fs::write(&plist, entitlements).map_err(|e| format!("{}: {e}", plist.display()))?;
    let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
    let flags: Vec<&str> = flags.iter().copied().chain([section.as_str()]).collect();
    objc_tool(sdk, name, &format!("{source}\n/* entitlements:\n{entitlements}*/\n"), &flags)
}

/// Builds (or reuses) another of simee's in-device C programs for `sdk`'s simulator, cached
/// beside the shaper (once per `source`), and returns its path. `flags` are clang's.
pub fn c_tool(sdk: Sdk, name: &str, source: &str, flags: &[&str]) -> Result<PathBuf, String> {
    build(sdk, name, "", source, flags)
}

/// Builds (or reuses) a C library another part of simee inserts into a device's processes, for
/// `sdk`'s simulator, cached beside the shaper (once per `source`), and returns its path. `flags`
/// are clang's: frameworks and linker options.
pub fn c_dylib(sdk: Sdk, name: &str, source: &str, flags: &[&str]) -> Result<PathBuf, String> {
    let flags: Vec<&str> = std::iter::once("-dynamiclib").chain(flags.iter().copied()).collect();
    build(sdk, name, ".dylib", source, &flags)
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(format!("{cmd:?} failed: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

/// The environment that makes a launched simulator process shaped by `udid`'s profile.
pub fn launch_env(udid: &str, dylib: &Path) -> Vec<(String, String)> {
    vec![(sim_core::dyld::VAR.into(), dylib.display().to_string()), (PROFILE_ENV.into(), profile_path(udid).display().to_string())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fail_reads_back_from_the_conf_and_reports_its_hits() {
        let what = sim_core::net_fail::Fail::from_words(&["dns", "a.test", "2", "30"]).expect("fail");
        let fail = ProfileFail { what, since_ms: 1_000 };
        let p = Profile { latency_ms: 5, fail: Some(fail.clone()), ..Profile::default() };
        assert!(p.to_conf().contains("\nfail dns a.test 2 31000 1000\n"), "{}", p.to_conf());
        assert_eq!(Profile::from_conf(&p.to_conf()), p);
        let udid = "no-such-device-fail-report";
        assert_eq!(fail_report(udid, &fail, 30_999).line(), "dns a.test 2 30 0 active");
        assert!(fail_report(udid, &fail, 31_000).ended);
    }

    #[test]
    fn loss_over_100_and_a_rule_without_a_pattern_are_refused() {
        assert!(Profile { loss_pct: 100, ..Profile::default() }.check().is_ok());
        let err = Profile { loss_pct: 150, ..Profile::default() }.check().expect_err("150");
        assert!(err.contains("`loss_pct`") && err.contains("0 to 100"), "{err}");
        let rule = |pattern: &str, loss: Option<u32>| Rule { pattern: pattern.into(), loss_pct: loss, ..Rule::default() };
        assert!(Profile { rules: vec![rule("example.com", Some(100))], ..Profile::default() }.check().is_ok());
        let err = Profile { rules: vec![rule("a.com", None), rule("  ", None)], ..Profile::default() }.check().expect_err("blank");
        assert!(err.starts_with("rules[1]:") && err.contains("`pattern`"), "{err}");
        let err = Profile { rules: vec![rule("a.com", Some(101))], ..Profile::default() }.check().expect_err("rule loss");
        assert!(err.contains("rules[0]") && err.contains("0 to 100"), "{err}");
    }

    #[test]
    fn a_profile_lives_under_the_state_dir_and_is_removed_with_its_device() {
        let dir = std::env::temp_dir().join(format!("simee-netshape-state-{}", std::process::id()));
        sim_core::state_dir::use_state_dir(dir.clone()).expect("the only test that names a state dir");
        let path = write_profile("UDID-1", &Profile { latency_ms: 5, ..Profile::default() }).expect("write");
        assert_eq!(path, dir.join("netshape/UDID-1.conf"));
        assert_eq!(read_profile("UDID-1").latency_ms, 5);
        remove_profile("UDID-1").expect("remove");
        assert!(!path.exists());
        remove_profile("UDID-1").expect("removing twice is fine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // DYLD_INSERT_LIBRARIES holds the device's unix paths; a Windows cache dir's `\\` isn't one.
    #[cfg(unix)]
    #[test]
    fn the_shapers_builds_are_known_in_dyld_insert_libraries() {
        // `build` names them `<name>-<source hash><ext>`.
        let built = cache_dir().join(format!("netshape-{:016x}.dylib", fnv1a(SOURCE)));
        assert!(DYLIB.owns(&built.display().to_string()));
        assert!(!DYLIB.owns(&cache_dir().join("carplay_shim-0001.dylib").display().to_string()));
        assert!(!DYLIB.owns("/d/simee/camera-1/libsimee-camera.dylib"));
    }

    #[test]
    fn a_library_is_named_by_rpath_and_a_program_not_at_all() {
        let flags = name_flags(Path::new("/c/uitrace-tvos-00ff.dylib"));
        assert_eq!(flags, ["-install_name", "@rpath/uitrace-tvos-00ff.dylib", "-Wl,-headerpad_max_install_names"]);
        assert!(name_flags(Path::new("/c/scproxy-00ff")).is_empty());
    }

    #[test]
    fn each_runtime_gets_its_own_simulator_sdk() {
        let rt = "com.apple.CoreSimulator.SimRuntime.";
        assert_eq!(Sdk::for_runtime(&format!("{rt}iOS-18-0")), Ok(Sdk::Ios));
        // Device-specific runtimes (iOS 27.2 for the iPhone Duo) are iOS too.
        assert_eq!(Sdk::for_runtime(&format!("{rt}iOS-27-2-iPhone19-4")), Ok(Sdk::Ios));
        assert_eq!(Sdk::for_runtime(&format!("{rt}tvOS-26-5")), Ok(Sdk::Tvos));
        for other in ["watchOS-26-5", "xrOS-26-5"] {
            assert!(Sdk::for_runtime(&format!("{rt}{other}")).expect_err(other).contains("iOS, iPadOS and tvOS"));
        }
        // The accessibility helper is built for all four platforms (#2522).
        let helper = |name: &str| Sdk::for_helper(&format!("{rt}{name}"));
        assert_eq!(helper("iOS-27-2"), Ok(Sdk::Ios));
        assert_eq!(helper("tvOS-26-5"), Ok(Sdk::Tvos));
        assert_eq!(helper("watchOS-27-2"), Ok(Sdk::Watchos));
        assert_eq!(helper("xrOS-27-2"), Ok(Sdk::Xros));
        assert!(helper("fooOS-1-0").is_err() && Sdk::for_helper("").is_err());
        assert_eq!((Sdk::Ios.sdk(), Sdk::Ios.target(), Sdk::Ios.suffix()), ("iphonesimulator", "arm64-apple-ios15.0-simulator", ""));
        assert_eq!((Sdk::Tvos.sdk(), Sdk::Tvos.target()), ("appletvsimulator", "arm64-apple-tvos15.0-simulator"));
        let tv = Sdk::Tvos.dns_services_tbd();
        assert!(tv.contains("arm64-tvos-simulator") && !tv.contains("ios-simulator"));
        assert_eq!(Sdk::Ios.dns_services_tbd(), DNS_SERVICES_TBD);
    }

    #[test]
    fn rates_match_the_hosts_profile() {
        let p = Profile {
            down_kbps: 780,
            up_kbps: 330,
            rules: vec![
                Rule { pattern: "example.com".into(), down_kbps: Some(50), ..Rule::default() },
                Rule { pattern: "off.org".into(), offline: Some(true), ..Rule::default() },
            ],
            ..Profile::default()
        };
        for host in ["example.com", "api.example.com", "other.org", "off.org"] {
            let full = p.for_host(host);
            assert_eq!((p.rate_kbps(host, true), p.rate_kbps(host, false)), (full.up_kbps, full.down_kbps), "{host}");
            assert_eq!(p.offline_for(host), full.offline, "{host}");
        }
    }

    #[test]
    fn conf_round_trips_and_presets_exist() {
        let p = Profile {
            bundle_id: None,
            offline: true,
            latency_ms: 250,
            down_kbps: 780,
            up_kbps: 330,
            loss_pct: 150,
            port_base: 40000,
            port_count: 500,
            rules: vec![Rule { pattern: "example.com".into(), offline: Some(true), latency_ms: Some(900), ..Rule::default() }],
            fail: None,
        };
        let back = Profile::from_conf(&p.to_conf());
        assert_eq!(back, Profile { loss_pct: 100, ..p.clone() });
        // For one app, every line names it.
        let one = Profile { bundle_id: Some("com.example.app".into()), loss_pct: 5, ..p };
        assert!(one.to_conf().lines().all(|l| l.starts_with("app com.example.app ")), "{}", one.to_conf());
        assert_eq!(Profile::from_conf(&one.to_conf()), one);
        assert_eq!(Profile::preset("offline").map(|p| p.offline), Some(true));
        assert_eq!(Profile::preset("3g").map(|p| p.latency_ms), Some(200));
        assert_eq!(Profile::preset("nope"), None);
        assert_eq!(Profile::from_conf("garbage\nlatency_ms = 9\n").latency_ms, 9);
    }

    #[test]
    fn rules_match_hosts_and_cidrs() {
        let r = |p: &str| Rule { pattern: p.into(), ..Rule::default() };
        assert!(r("example.com").matches("api.example.com"));
        assert!(r("example.com").matches("EXAMPLE.com"));
        assert!(!r("example.com").matches("badexample.com"));
        assert!(r("10.0.0.0/8").matches("10.2.3.4"));
        assert!(!r("10.0.0.0/8").matches("11.0.0.1"));
        assert!(r("2001:db8::/32").matches("[2001:db8::1]"));
        assert!(r("192.168.1.5").matches("192.168.1.5"));
        assert!(r("*").matches("anything"));
        let p = Profile {
            latency_ms: 10,
            rules: vec![Rule { pattern: "slow.test".into(), latency_ms: Some(500), ..Rule::default() }],
            ..Profile::default()
        };
        assert_eq!(p.for_host("a.slow.test").latency_ms, 500);
        assert_eq!(p.for_host("fast.test").latency_ms, 10);
    }

    #[test]
    fn source_version_changes_the_cache_name() {
        assert_ne!(fnv1a("a"), fnv1a("b"));
    }

    #[test]
    fn simees_own_device_proxy_is_told_from_another_tools() {
        // As iOS 27.2 prints them.
        let ours = "{\n    ExceptionsList =     (\n        localhost,\n        \"127.0.0.1\"\n    );\n    HTTPEnable = 1;\n    HTTPPort = 53666;\n    \
                    HTTPProxy = \"127.0.0.1\";\n    HTTPSEnable = 1;\n    HTTPSPort = 53666;\n    HTTPSProxy = \"127.0.0.1\";\n    SOCKSEnable = 1;\n    \
                    SOCKSPort = 53666;\n    SOCKSProxy = \"127.0.0.1\";\n}\nCFNetwork HTTPSEnable=1 HTTPSProxy=127.0.0.1\n";
        assert!(is_simee_proxy(ours));
        assert!(!is_simee_proxy("(none)\nCFNetwork HTTPSEnable=(null) HTTPSProxy=(null)\n"));
        assert!(!is_simee_proxy(&ours.replace("SOCKSPort = 53666", "SOCKSPort = 8889")), "a debugging proxy's own ports");
        assert!(!is_simee_proxy(&ours.replace("127.0.0.1", "proxy.example.com")));
    }
}
