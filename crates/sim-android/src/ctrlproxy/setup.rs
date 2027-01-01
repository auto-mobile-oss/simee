//! CtrlProxy's APK on a device (#3324): installed with `adb install -r`, its accessibility service
//! enabled in `enabled_accessibility_services` beside the services already there, read back as a
//! status, and disabled and uninstalled again. The package, service and the readings of the dumps
//! are `sim_guest::ctrlproxy::android`; every step here is adb's, so it runs over simee's own adb
//! client (native) or the `adb` binary (stock) the same way.
//!
//! The one thing that needs the binary on either path is the port forward that the status probe
//! answers through, so [`status`] takes an adb for it apart: without an `adb` binary the probe says so
//! and `answering` stays false.

use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::time::Duration;

use sim_guest::ctrlproxy::DEFAULT_PORT;
use sim_guest::ctrlproxy::android::{self as pure, ENABLED_KEY, SERVICES_KEY, Status};

use super::{Client, Timeouts};
use crate::apps::Adb;

/// What a status read found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub status: Status,
    /// The enabled services, CtrlProxy's among them or not.
    pub services: Vec<String>,
    /// The host port the probe forwarded to the service's, `None` when it didn't try.
    pub port: Option<u16>,
    /// The commands CtrlProxy answered `connected` with, when it answered.
    pub supported_commands: Option<usize>,
    /// Why the probe didn't reach it.
    pub probe_error: Option<String>,
}

/// What an enable did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Enabled {
    /// The services listed before, then after.
    pub before: Vec<String>,
    pub after: Vec<String>,
    /// Whether the list or `accessibility_enabled` was written; `false` when both already held.
    pub changed: bool,
}

/// What a remove did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    /// The services the device lists now: what was there before CtrlProxy was enabled.
    pub services: Vec<String>,
    /// Whether the service was in the list and taken out.
    pub disabled: bool,
    /// Whether the package was installed and is gone.
    pub uninstalled: bool,
}

/// `adb install -r <apk>`: an `.apk` file, as `Adb::install` takes. Android won't replace a CtrlProxy
/// signed with another key; the error says to take that one off, which is left to the user (#4732).
pub fn install(adb: &Adb, apk: &Path) -> Result<(), String> {
    if apk.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() != Some("apk") {
        return Err(format!("{} isn't an .apk (build it with scripts/ondevice-build.sh android)", apk.display()));
    }
    adb.install(apk).map_err(|e| {
        if e.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
            "the CtrlProxy on the device is signed with another key (another build made it), so Android won't replace it: uninstall it \
             first with `simee ctrlproxy <device> remove` (`ctrlproxy {action: remove}`), then install and enable this one \
             (INSTALL_FAILED_UPDATE_INCOMPATIBLE)"
                .to_owned()
        } else {
            e
        }
    })
}

/// Runs `argv` in the guest's shell: its output when it exited 0, the error otherwise.
fn shell(adb: &Adb, argv: &[String]) -> Result<String, String> {
    let line = argv.iter().map(|w| word(w)).collect::<Vec<_>>().join(" ");
    let (ok, text) = adb.shell_output(&line, adb.deadlines.query)?;
    if ok { Ok(text) } else { Err(format!("`{}` failed: {}", argv.join(" "), text.trim())) }
}

/// `w` as one word for the guest's shell, quoted only when it has characters the shell would read.
fn word(w: &str) -> String {
    if !w.is_empty()
        && w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | ':' | '=' | '@' | '%' | '+' | ',' | '-'))
    {
        w.to_owned()
    } else {
        crate::apps::shell_quote(w)
    }
}

/// The package dump's reading.
fn package(adb: &Adb) -> Result<(bool, Option<String>, Option<u64>), String> {
    // `dumpsys` exits 0 for a package it doesn't know, so the output is the answer.
    Ok(pure::parse_package(&shell(adb, &pure::dump_package())?))
}

fn services(adb: &Adb) -> Result<Vec<String>, String> {
    Ok(pure::parse_services(&shell(adb, &pure::settings_get(SERVICES_KEY))?))
}

fn accessibility_on(adb: &Adb) -> Result<bool, String> {
    Ok(shell(adb, &pure::settings_get(ENABLED_KEY))?.trim() == "1")
}

/// Adds CtrlProxy's service to the enabled list, the services already there kept in their order,
/// and turns accessibility on. The package must be installed. Enabling what is enabled writes nothing.
pub fn enable(adb: &Adb) -> Result<Enabled, String> {
    if !package(adb)?.0 {
        return Err(format!("{} isn't installed (ctrlproxy action install first)", pure::PACKAGE));
    }
    let before = services(adb)?;
    let mut changed = false;
    let after = match pure::with_service(&before) {
        Some(next) => {
            put_services(adb, &next)?;
            changed = true;
            next
        }
        None => before.clone(),
    };
    if !accessibility_on(adb)? {
        shell(adb, &pure::settings_put(ENABLED_KEY, "1"))?;
        changed = true;
    }
    Ok(Enabled { before, after, changed })
}

/// Writes the enabled services and sees them stay. Just after an install the system may still be
/// taking the package in, and then writes back the list it had read before, without the new
/// service (API 36, 1 of 12 enables right after an install), so the write is made again.
fn put_services(adb: &Adb, next: &[String]) -> Result<(), String> {
    for _ in 0..PUT_TRIES {
        shell(adb, &pure::settings_put(SERVICES_KEY, &pure::join_services(next)))?;
        let mut held = true;
        for _ in 0..HOLD_READS {
            std::thread::sleep(HOLD_POLL);
            held = services(adb)?.iter().any(|e| pure::is_service(e));
            if !held {
                break;
            }
        }
        if held {
            return Ok(());
        }
    }
    Err(format!("the device dropped {} from {SERVICES_KEY} {PUT_TRIES} times in a row", pure::SERVICE))
}

/// How often a dropped service is written again, and the reads (over about 0.3 s) that must all find it.
const PUT_TRIES: u32 = 5;
const HOLD_READS: u32 = 3;
const HOLD_POLL: Duration = Duration::from_millis(100);

/// Reads whether CtrlProxy is installed, enabled, bound by the system and answering on its WebSocket
/// port. A probe is tried when the service is enabled: `port` is the host port to forward to the
/// service's (a free one when `None`) through `tunnel`, the device's `adb` binary, taken down again after.
pub fn status(adb: &Adb, tunnel: &Adb, port: Option<u16>, timeouts: Timeouts) -> Result<Report, String> {
    let (installed, version_name, version_code) = package(adb)?;
    let mut report = Report {
        status: Status { installed, version_name, version_code, ..Status::default() },
        services: Vec::new(),
        port: None,
        supported_commands: None,
        probe_error: None,
    };
    if !installed {
        return Ok(report);
    }
    report.services = services(adb)?;
    report.status.enabled = report.services.iter().any(|e| pure::is_service(e));
    if !report.status.enabled {
        return Ok(report);
    }
    report.status.bound = pure::parse_bound(&shell(adb, &pure::dump_accessibility())?);
    let host = match port {
        Some(p) => p,
        None => free_port()?,
    };
    report.port = Some(host);
    match Client::connect_forwarded(tunnel, host, Some(DEFAULT_PORT), timeouts) {
        Ok(client) => {
            report.status.answering = true;
            report.supported_commands = Some(client.supported_commands().len());
        }
        Err(e) => report.probe_error = Some(e.to_string()),
    }
    // The forward may not exist (the bind failed); a removal that finds none is not worth a report.
    let _ = tunnel.remove_forward(host);
    Ok(report)
}

/// Takes CtrlProxy's service out of the enabled list, the others as they were, then uninstalls the
/// package. With no services left, the list is deleted and accessibility turned off.
pub fn remove(adb: &Adb) -> Result<Removed, String> {
    let before = services(adb)?;
    let mut now = before.clone();
    let disabled = match pure::without_service(&before) {
        Some(next) => {
            if next.is_empty() {
                shell(adb, &pure::settings_delete(SERVICES_KEY))?;
                shell(adb, &pure::settings_put(ENABLED_KEY, "0"))?;
            } else {
                shell(adb, &pure::settings_put(SERVICES_KEY, &pure::join_services(&next)))?;
            }
            now = next;
            true
        }
        None => false,
    };
    let uninstalled = package(adb)?.0;
    if uninstalled {
        adb.uninstall(pure::PACKAGE)?;
    }
    Ok(Removed { services: now, disabled, uninstalled })
}

/// A host port nothing listens on now.
pub fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("no free host port: {e}"))?;
    listener.local_addr().map(|a| a.port()).map_err(|e| e.to_string())
}

/// The probe's deadlines: a service that is bound answers at once.
pub const PROBE: Timeouts = Timeouts { connect: Duration::from_secs(3), call: Duration::from_secs(3) };
