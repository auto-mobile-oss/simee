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
//!   (`<N>.log` in the user's own `~/.simee/run/netsim`, [`log_root`]) are recorded in each member's `<avd>/simee/netsim.json`.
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

/// Whether process `pid` exists (a live process of another user counts).
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    let Some(p) = i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw) else { return false };
    matches!(rustix::process::test_kill_process(p), Ok(()) | Err(rustix::io::Errno::PERM))
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    emu_hvf::host::process_alive(pid)
}

#[cfg(not(any(unix, windows)))]
fn pid_alive(_pid: u32) -> bool {
    true
}

/// `instance`'s ini file in `dir`, unless the netsimd it names is gone (a crash leaves its file,
/// and its port may since belong to someone else).
fn read_ini(dir: &Path, instance: u32) -> Option<netsim::Ini> {
    let ini = std::fs::read_to_string(dir.join(netsim::ini_name(Some(instance)))).ok().map(|t| netsim::parse_ini(&t))?;
    match ini.pid {
        Some(pid) if !pid_alive(pid) => None,
        _ => Some(ini),
    }
}

pub fn addr(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Where emu keeps the logs of the netsimds it starts, per host user: next to the segments'
/// directory (`$XDG_RUNTIME_DIR/simee/netsim`, else `~/.simee/run/netsim`), else a directory in
/// the temporary directory named for the user. Never a shared name in `/tmp`, where another user
/// could plant a link to a file of ours.
fn log_root() -> PathBuf {
    #[cfg(unix)]
    {
        emu_proto::segment::default_root(|k| std::env::var(k).ok())
            .and_then(|r| r.parent().map(|p| p.join("netsim")))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("simee-netsim-{}", rustix::process::geteuid().as_raw())))
    }
    // %TEMP% is the user's own.
    #[cfg(not(unix))]
    std::env::temp_dir().join("simee-netsim")
}

/// Makes `dir` (`0700`) and checks it is this user's private directory with trusted parents (as
/// `-net-segment`'s is); its resolved path.
fn log_dir(dir: &Path) -> Result<PathBuf> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    return emu_vmm::net::segment::secure_dir(dir, "netsimd's log directory").map_err(Into::into);
    #[cfg(not(unix))]
    Ok(dir.to_path_buf())
}

/// Opens `path` to append to (another emu's netsimd may be writing it), never through a link.
fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    use sim_core::hostfs::OpenOptionsExt as _;
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true).mode(0o600);
    #[cfg(unix)]
    o.custom_flags(libc::O_NOFOLLOW);
    o.open(path)
}

/// Joins `group`'s netsimd as `device` (starting it when none runs): the link for the
/// `bluetooth` port and what to record.
pub fn join(group: &str, netsimd: &Path, device: &netsim::DeviceInfo) -> Result<(Arc<emu_vmm::bt::netsim::Link>, Joined)> {
    join_in(&ini_dir(), &log_root(), START_WAIT, group, netsimd, device)
}

/// [`join`] with netsimd's ini files in `inis`, its logs in `logs` and `wait` for a started one.
fn join_in(
    inis: &Path,
    logs: &Path,
    wait: Duration,
    group: &str,
    netsimd: &Path,
    device: &netsim::DeviceInfo,
) -> Result<(Arc<emu_vmm::bt::netsim::Link>, Joined)> {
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
    if let Some(ini) = read_ini(inis, instance)
        && let Some(port) = ini.tcp_port
        && let Ok(link) = emu_vmm::bt::netsim::Link::connect(addr(port), init.clone())
    {
        return Ok(joined(link, &ini, false));
    }
    if !netsimd.is_file() {
        bail!("{} isn't there (install the SDK's emulator package, or set SIMEE_NETSIMD)", netsimd.display());
    }
    let log_dir = log_dir(logs)?;
    let log_path = log_dir.join(format!("{instance}.log"));
    let log = open_log(&log_path).with_context(|| format!("opening {}", log_path.display()))?;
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
    // Its ini file names the port once it listens. Another emu's netsimd may have won the
    // instance's lock, and ours exits by design: then that one's ini file is the one to read, and
    // it may not be written yet, so ours exiting ends nothing but the deadline.
    let deadline = Instant::now() + wait;
    let mut exited = None;
    loop {
        if let Some(ini) = read_ini(inis, instance)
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
        if exited.is_none() {
            exited = child.try_wait().ok().flatten();
        }
        if Instant::now() >= deadline {
            let Some(status) = exited else {
                let _ = child.kill();
                let _ = child.wait();
                bail!("netsimd (pid {pid}) wrote no packet stream port within {}s; see {}", wait.as_secs(), log_path.display());
            };
            bail!(
                "netsimd exited ({status}) and no netsimd for instance {instance} listened within {}s; see {}",
                wait.as_secs(),
                log_path.display()
            );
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

    /// A fresh directory for one test, private (0700) whatever the umask: a umask of 002 (Ubuntu's
    /// default) would leave it group-writable, which `log_dir` rightly refuses.
    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-netsim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("test");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).expect("test");
        }
        d
    }

    fn write_ini(dir: &Path, group: &str, pid: u32, port: u16) {
        let path = dir.join(netsim::ini_name(Some(netsim::instance_for_group(group))));
        std::fs::write(path, format!("pid={pid}\ntcp.port={port}\n")).expect("test");
    }

    fn device() -> netsim::DeviceInfo {
        netsim::DeviceInfo { name: "x".into(), ..Default::default() }
    }

    #[test]
    fn a_live_netsimds_ini_is_joined_and_a_dead_ones_is_ignored() {
        let (inis, logs) = (scratch("ini-live"), scratch("ini-live-logs"));
        let server = std::net::TcpListener::bind("127.0.0.1:0").expect("test");
        let port = server.local_addr().expect("test").port();
        let g = "simee-test-live";
        write_ini(&inis, g, std::process::id(), port);
        let (link, j) = join_in(&inis, &logs, Duration::from_secs(1), g, Path::new("/nonexistent/netsimd"), &device()).expect("joined");
        assert_eq!((j.pid, j.tcp_port, j.started), (std::process::id(), port, false));
        link.close();
        // A netsimd that crashed left its file, naming a port that answers (someone else's now).
        let mut gone = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            gone.args(["/c", "exit"]);
        }
        let mut gone = gone.spawn().expect("test");
        let dead = gone.id();
        gone.wait().expect("test");
        write_ini(&inis, g, dead, port);
        let e = join_in(&inis, &logs, Duration::from_secs(1), g, Path::new("/nonexistent/netsimd"), &device()).err().expect("ignored");
        assert!(e.to_string().contains("isn't there"), "the dead one's ini isn't trusted: {e}");
        let _ = (std::fs::remove_dir_all(&inis), std::fs::remove_dir_all(&logs));
    }

    /// Two devices starting at once: one netsimd wins the instance's lock and the other exits by
    /// design, maybe before the winner writes its ini. The loser's device waits for the winner's.
    #[cfg(unix)]
    #[test]
    fn a_netsimd_that_lost_the_lock_waits_for_the_winners_ini() {
        let (inis, logs, bin) = (scratch("lost-lock"), scratch("lost-lock-logs"), scratch("lost-lock-bin"));
        let fake = bin.join("netsimd");
        sim_core::script::write_script(&fake, "echo lost the instance lock\nexit 1\n");
        let server = std::net::TcpListener::bind("127.0.0.1:0").expect("test");
        let port = server.local_addr().expect("test").port();
        let g = "simee-test-lost-lock";
        let winner = {
            let inis = inis.clone();
            std::thread::spawn(move || {
                // Long after the fake has exited.
                std::thread::sleep(Duration::from_millis(150));
                write_ini(&inis, g, std::process::id(), port);
            })
        };
        let (link, j) = join_in(&inis, &logs, Duration::from_secs(5), g, &fake, &device()).expect("joined the winner");
        winner.join().expect("test");
        assert!(!j.started, "the winner's netsimd, not ours");
        assert_eq!(j.tcp_port, port);
        link.close();
        // Nobody wins: the deadline ends it, naming the exit.
        // How soon the script exits depends on the host's load, so a deadline that passes first
        // gives the other error: retry with longer ones, and fail if none names the exit.
        let mut last = String::new();
        for wait in [Duration::from_millis(100), Duration::from_secs(1), Duration::from_secs(5)] {
            let e = join_in(&inis, &logs, wait, "simee-test-nobody", &fake, &device()).err().expect("no netsimd");
            last = e.to_string();
            if last.contains("exited") {
                break;
            }
        }
        assert!(last.contains("exited"), "{last}");
        let _ = [inis, logs, bin].iter().map(std::fs::remove_dir_all).count();
    }

    #[cfg(unix)]
    #[test]
    fn the_log_is_appended_in_a_private_directory_and_never_through_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch("log");
        let dir = log_dir(&root.join("netsim")).expect("made");
        assert_eq!(std::fs::metadata(&dir).expect("test").permissions().mode() & 0o777, 0o700);
        let log = dir.join("1.log");
        std::fs::write(&log, "a live netsimd's lines\n").expect("test");
        drop(open_log(&log).expect("test"));
        assert_eq!(std::fs::read_to_string(&log).expect("test"), "a live netsimd's lines\n", "appended, not truncated");
        // A link planted where the log goes is refused, and its target untouched.
        let victim = root.join("victim");
        std::fs::write(&victim, "keep").expect("test");
        std::os::unix::fs::symlink(&victim, dir.join("2.log")).expect("test");
        assert!(open_log(&dir.join("2.log")).is_err());
        assert_eq!(std::fs::read_to_string(&victim).expect("test"), "keep");
        // A directory others can write to is refused.
        let open = root.join("open");
        std::fs::create_dir(&open).expect("test");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).expect("test");
        let e = log_dir(&open).expect_err("refused").to_string();
        assert!(e.contains("writable by others"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn logs_live_in_the_users_own_directory_not_a_shared_one() {
        assert_ne!(log_root(), std::env::temp_dir().join("simee-netsim"), "a name every user shares");
    }

    #[test]
    fn a_missing_netsimd_is_an_error_the_caller_falls_back_on() {
        let d = netsim::DeviceInfo { name: "x".into(), ..Default::default() };
        // A group nobody runs (its ini file absent) and no binary.
        let e = join("simee-test-no-such-group-7f3a", Path::new("/nonexistent/netsimd"), &d).err().expect("no netsimd").to_string();
        assert!(e.contains("isn't there"), "{e}");
    }
}
