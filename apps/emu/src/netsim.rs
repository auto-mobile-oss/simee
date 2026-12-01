//! Joining a netsimd (#1454, #435): which group a device's Bluetooth is in, finding that group's
//! netsimd or starting one, and connecting the `bluetooth` port to it.
//!
//! - The group comes from `-bt-netsim GROUP`, else `SIMEE_BT_NETSIM`, else the device's first
//!   `bt-netsim` link (`<avd>/simee/links.json`; the link's id is the group). No group: the
//!   built-in controller, with no netsimd and no peers (the default, so farms stay cheap).
//! - One netsimd per group and host user: instance [`sim_core::netsim::instance_for_group`], whose
//!   ini file (`$TMPDIR/netsim_<N>.ini`) names its packet stream's port. A device joins a running
//!   one, or starts it from the SDK (`<sdk>/emulator/netsimd`, or `SIMEE_NETSIMD`) in its own
//!   process group, so a Ctrl-C to one emu doesn't stop the others' netsimd. Its PID and log
//!   (`$TMPDIR/simee-netsim/<N>.log`) are recorded in each member's `<avd>/simee/netsim.json`.
//! - netsimd stops itself once its last device has left for [`IDLE_SHUTDOWN_MS`] (its own idle
//!   shutdown): an emu's connection closes when the process exits, however it exits, so the last
//!   emu out stops it without a signal from anyone, and a member that reboots rejoins in time.
//! - Anything failing on the way prints why and leaves the built-in controller in place.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use sim_core::netsim::{self, Joined};

/// How long netsimd keeps running with no devices: long enough for a member's reboot.
pub const IDLE_SHUTDOWN_MS: u64 = 15_000;
/// How long a started netsimd may take to write its ini file.
const START_WAIT: Duration = Duration::from_secs(10);

/// The group this device's Bluetooth joins, and where that came from.
pub fn group(flag: Option<&str>, env: Option<String>, links_json: Option<&str>, avd: &str) -> Result<Option<(String, &'static str)>> {
    let (g, from) = if let Some(f) = flag {
        (f.to_string(), "-bt-netsim")
    } else if let Some(e) = env.filter(|e| !e.is_empty()) {
        (e, "SIMEE_BT_NETSIM")
    } else if let Some(g) = links_json.and_then(|t| netsim::group_from_links_file(t, avd)) {
        (g, "its bt-netsim link")
    } else {
        return Ok(None);
    };
    netsim::check_group(&g).map_err(|e| anyhow!(e))?;
    Ok(Some((g, from)))
}

/// The SDK's netsimd: `SIMEE_NETSIMD`, else `<sdk>/emulator/netsimd`.
pub fn netsimd_path(sdk: &Path, env: Option<PathBuf>) -> PathBuf {
    env.unwrap_or_else(|| sdk.join("emulator").join(if cfg!(windows) { "netsimd.exe" } else { "netsimd" }))
}

/// Where netsimd writes its ini files: the temporary directory it reads `TMPDIR` for.
fn ini_dir() -> PathBuf {
    std::env::temp_dir()
}

fn read_ini(instance: u32) -> Option<netsim::Ini> {
    std::fs::read_to_string(ini_dir().join(netsim::ini_name(Some(instance)))).ok().map(|t| netsim::parse_ini(&t))
}

fn addr(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Joins `group`'s netsimd as `device` (starting it when none runs): the link for the
/// `bluetooth` port and what to record.
pub fn join(group: &str, netsimd: &Path, device: &netsim::DeviceInfo) -> Result<(Arc<emu_vmm::bt::netsim::Link>, Joined)> {
    let instance = netsim::instance_for_group(group);
    let init = netsim::init_frame(device);
    let joined = |link, ini: &netsim::Ini, started| -> (Arc<emu_vmm::bt::netsim::Link>, Joined) {
        let j = Joined {
            group: group.into(),
            instance,
            pid: ini.pid.unwrap_or(0),
            tcp_port: ini.tcp_port.unwrap_or(0),
            address: netsim::format_address(device.address),
            emu_pid: std::process::id(),
            started,
        };
        (link, j)
    };
    // A running netsimd: its ini file names a packet stream that answers.
    if let Some(ini) = read_ini(instance)
        && let Some(port) = ini.tcp_port
        && let Ok(link) = emu_vmm::bt::netsim::Link::connect(addr(port), init.clone())
    {
        return Ok(joined(link, &ini, false));
    }
    if !netsimd.is_file() {
        bail!("{} isn't there (install the SDK's emulator package, or set SIMEE_NETSIMD)", netsimd.display());
    }
    let log_dir = ini_dir().join("simee-netsim");
    std::fs::create_dir_all(&log_dir).with_context(|| format!("creating {}", log_dir.display()))?;
    let log_path = log_dir.join(format!("{instance}.log"));
    let log = std::fs::File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;
    let mut cmd = std::process::Command::new(netsimd);
    cmd.args(netsim::netsimd_args(instance, IDLE_SHUTDOWN_MS)).stdin(std::process::Stdio::null()).stdout(log.try_clone()?).stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().with_context(|| format!("starting {}", netsimd.display()))?;
    let pid = child.id();
    eprintln!("emu: bluetooth: started netsimd (pid {pid}, instance {instance}, log {})", log_path.display());
    // Its ini file names the port once it listens. Another emu may have won the instance's lock
    // (its netsimd exits): then that one's ini file is the one to read.
    let deadline = Instant::now() + START_WAIT;
    loop {
        if let Some(ini) = read_ini(instance)
            && let Some(port) = ini.tcp_port
            && let Ok(link) = emu_vmm::bt::netsim::Link::connect(addr(port), init.clone())
        {
            let ours = ini.pid == Some(pid);
            // Reap ours in the background whenever it exits, so it never lingers as a zombie.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(joined(link, &ini, ours));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("netsimd (pid {pid}) wrote no packet stream port within {}s; see {}", START_WAIT.as_secs(), log_path.display());
        }
        if let Ok(Some(status)) = child.try_wait()
            && read_ini(instance).is_none()
        {
            bail!("netsimd exited ({status}) before it listened; see {}", log_path.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Records `joined` in the device's state directory ([`netsim::JOINED_FILE`]).
pub fn record(state_dir: &Path, joined: &Joined) -> Result<()> {
    let path = state_dir.join(netsim::JOINED_FILE);
    std::fs::write(&path, netsim::joined_text(joined)).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_wins_then_the_environment_then_the_links() {
        let links = r#"{"links":[{"id":"lnk-0000abcd","kind":"headset-phone","mechanism":"bt-netsim","rev":1,
            "members":[{"platform":"android","device":"glasses","role":"headset"},{"platform":"android","device":"pixel","role":"phone"}]}]}"#;
        assert_eq!(group(Some("a"), Some("b".into()), Some(links), "pixel").expect("test"), Some(("a".into(), "-bt-netsim")));
        assert_eq!(group(None, Some("b".into()), Some(links), "pixel").expect("test"), Some(("b".into(), "SIMEE_BT_NETSIM")));
        assert_eq!(
            group(None, Some(String::new()), Some(links), "PIXEL").expect("test"),
            Some(("lnk-0000abcd".into(), "its bt-netsim link"))
        );
        assert_eq!(group(None, None, Some(links), "other").expect("test"), None, "a copy naming another device is a clone's");
        assert_eq!(group(None, None, None, "pixel").expect("test"), None, "no group: the built-in controller");
        assert!(group(Some("a b"), None, None, "pixel").is_err());
    }

    #[test]
    fn netsimd_is_the_sdks_unless_named() {
        assert_eq!(
            netsimd_path(Path::new("/sdk"), None),
            Path::new("/sdk/emulator").join(if cfg!(windows) { "netsimd.exe" } else { "netsimd" })
        );
        assert_eq!(netsimd_path(Path::new("/sdk"), Some("/x/netsimd".into())), Path::new("/x/netsimd"));
    }

    #[test]
    fn the_record_lands_in_the_state_directory() {
        let dir = std::env::temp_dir().join(format!("emu-netsim-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test");
        let j = Joined {
            group: "lnk-0000abcd".into(),
            instance: 1234,
            pid: 5,
            tcp_port: 6,
            address: "BB:BB:BB:00:00:01".into(),
            emu_pid: 7,
            started: true,
        };
        record(&dir, &j).expect("test");
        let text = std::fs::read_to_string(dir.join(netsim::JOINED_FILE)).expect("test");
        assert_eq!(netsim::parse_joined(&text), Some(j));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_netsimd_is_an_error_the_caller_falls_back_on() {
        let d = netsim::DeviceInfo { name: "x".into(), ..Default::default() };
        // A group nobody runs (its ini file absent) and no binary.
        let e = join("simee-test-no-such-group-7f3a", Path::new("/nonexistent/netsimd"), &d).err().expect("no netsimd").to_string();
        assert!(e.contains("isn't there"), "{e}");
    }
}
