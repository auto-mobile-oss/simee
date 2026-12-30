//! `SIMEE_NAMESPACE` / `--namespace` (#4243): applying a namespace to this process, and the
//! shared-server guard. The derivation and the guard's rule are `sim_core::namespace`; this does
//! the I/O: the port claims and re-running the command with the derived environment (`unsafe`
//! is forbidden here, so no `set_var`).
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use sim_core::namespace as ns;

/// How long a port claim whose server never came up still holds its block.
const CLAIM_GRACE: Duration = Duration::from_secs(600);

/// The namespace the command line or environment names: `--namespace NAME` / `--namespace=NAME`
/// in `args` (scanned up to a `--`), else `$SIMEE_NAMESPACE`. Empty is none.
pub fn requested(args: &[OsString], env: Option<OsString>) -> Option<String> {
    let mut found = None;
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        let a = a.to_string_lossy();
        if a == "--" {
            break;
        }
        if a == "--namespace" {
            found = it.next().map(|v| v.to_string_lossy().into_owned());
        } else if let Some(v) = a.strip_prefix("--namespace=") {
            found = Some(v.to_owned());
        }
    }
    found.or_else(|| env.map(|v| v.to_string_lossy().into_owned())).filter(|n| !n.is_empty())
}

/// Whether `--allow-shared` is among `args`, or `$SIMEE_ALLOW_SHARED` is on.
pub fn allow_shared(args: &[OsString], env: Option<OsString>) -> bool {
    args.iter().skip(1).take_while(|a| *a != "--").any(|a| a == "--allow-shared") || env.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Derives the namespace `name` for this host, claiming its console-port block.
pub fn resolve(name: &str, ports_set: bool) -> Result<ns::Derived> {
    let tmp = std::env::temp_dir();
    let ports = if ports_set { *ns::POOL.start()..=*ns::POOL.start() + ns::BLOCK - 1 } else { claim_ports(name, &tmp)? };
    ns::derive(name, &tmp, Path::new("/tmp"), sim_core::state_dir::user_state_dir().as_deref(), ports).map_err(anyhow::Error::msg)
}

/// A port block for `name`: the one it already claimed, else the first free from its hash. A
/// claim is a file `<tmp>/simee-ns/<first port>` holding the name; another name's claim holds
/// while its socket exists or the claim is younger than [`CLAIM_GRACE`].
fn claim_ports(name: &str, tmp: &Path) -> Result<std::ops::RangeInclusive<u16>> {
    let dir = tmp.join("simee-ns");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let owner = |first: u16| std::fs::read_to_string(dir.join(first.to_string())).ok();
    loop {
        let own = |p: u16| owner(p).is_some_and(|n| n.trim() == name);
        let held = |p: u16| {
            let Some(other) = owner(p) else { return false };
            if other.trim() == name {
                return false;
            }
            let young = std::fs::metadata(dir.join(p.to_string()))
                .and_then(|m| m.modified())
                .is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() < CLAIM_GRACE);
            young || ns::socket_path(tmp, Path::new("/tmp"), &ns::hash10(other.trim())).exists()
        };
        let block = ns::POOL.clone().step_by(usize::from(ns::BLOCK)).find(|p| own(*p)).map(|p| p..=p + ns::BLOCK - 1);
        let block = match block {
            Some(b) => b,
            None => ns::port_block(name, &ns::POOL, &held)
                .ok_or_else(|| anyhow::anyhow!("every console-port block is held by another namespace"))?,
        };
        let file = dir.join(block.start().to_string());
        if own(*block.start()) {
            return Ok(block);
        }
        // A free block, or a stale claim: take it atomically, or look again if someone else did.
        let _ = std::fs::remove_file(&file);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&file) {
            Ok(mut f) => {
                std::io::Write::write_all(&mut f, name.as_bytes())?;
                return Ok(block);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("claiming {}", file.display())),
        }
    }
}

/// Runs this command again with the namespace's variables (only those the caller left unset),
/// `SIMEE_NAMESPACE` and the applied marker ([`rerun_with`]).
pub fn rerun(name: &str, derived: &ns::Derived) -> Result<std::convert::Infallible> {
    let mut vars = derived.env(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    if vars.iter().any(|(k, _)| *k == sim_core::device::DEVICE_SET_ENV)
        && let Some(other) = ns::device_set(&derived.state_dir).other
    {
        eprintln!("simee: the namespace `{name}` {}", two_sets(&derived.device_set, &other));
    }
    vars.extend([(ns::ENV, name.into()), (ns::APPLIED_ENV, "1".into())]);
    rerun_with(vars, "in the namespace")
}

/// What to say when an older simee's device set and this one's both have devices ([`ns::device_set`]).
fn two_sets(used: &Path, other: &Path) -> String {
    format!(
        "has devices in two iOS device sets: this uses {}; --set {} (or SIMEE_IOS_DEVICE_SET) reaches the others",
        used.display(),
        other.display()
    )
}

/// The directory flags (`--state-dir`, `--cache-dir`, `--avd-dir` and the others), each with its
/// variable: runs this command again with the variables set, made absolute, unless they already are,
/// and with the platform's own that they stand for ([`sim_core::dirs::platform_vars`]).
/// `--state-dir` is refused in a namespace, whose own state directory and socket it would split.
pub fn enter_dirs(flags: &[(&str, &'static str, Option<&Path>)], namespace: Option<&str>) -> Result<()> {
    let mut vars: Vec<(&'static str, OsString)> = Vec::new();
    for (flag, key, dir) in flags {
        let Some(dir) = dir else { continue };
        if let Some(name) = namespace.filter(|_| *flag == "--state-dir") {
            anyhow::bail!("--state-dir and the namespace `{name}` (--namespace or SIMEE_NAMESPACE) both name a state directory: use one");
        }
        let dir = std::path::absolute(dir).with_context(|| format!("{flag} {}", dir.display()))?;
        if std::env::var_os(key).is_none_or(|v| v != *dir.as_os_str()) {
            vars.push((*key, dir.into_os_string()));
        }
    }
    let given = |k: &str| vars.iter().find(|(key, _)| *key == k).map(|(_, v)| v.clone()).or_else(|| std::env::var_os(k));
    let platform = sim_core::dirs::platform_vars(&given);
    vars.extend(platform);
    if vars.is_empty() {
        return Ok(());
    }
    match rerun_with(vars, "with the given directories")? {}
}

/// Runs this command again with `vars` set; `why` ends the error's "re-running simee". Never
/// returns on unix; elsewhere it ends with the child's exit code.
pub fn rerun_with(vars: Vec<(&'static str, OsString)>, why: &str) -> Result<std::convert::Infallible> {
    let exe = std::env::current_exe().context("finding simee's own path")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1)).envs(vars);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec()).with_context(|| format!("re-running simee {why}"))
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status().with_context(|| format!("re-running simee {why}"))?;
        std::process::exit(status.code().unwrap_or(1))
    }
}

/// The namespace's resolved values, for `doctor`: what a command here would use.
pub fn describe(name: &str) -> Vec<(String, String)> {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let mut rows = vec![
        ("namespace".into(), name.to_owned()),
        ("socket".into(), var("SIMEE_SOCKET")),
        ("state dir".into(), var("SIMEE_STATE_DIR")),
        ("console ports".into(), var("SIMEE_EMU_PORTS")),
        ("iOS device set".into(), var("SIMEE_IOS_DEVICE_SET")),
    ];
    let used = std::path::PathBuf::from(var("SIMEE_IOS_DEVICE_SET"));
    let sets = used.parent().map(ns::device_set).filter(|sets| sets.path == used);
    if let Some(other) = sets.and_then(|sets| sets.other) {
        rows.push(("another set".into(), format!("{} has devices too: --set reaches them", other.display())));
    }
    rows
}

/// The guard for a command that would use `socket`: refuses when a namespace or `SIMEE_STATE_DIR`
/// isolates it but the socket is the default one, and a server there is reachable (it exists, or
/// `reaches` says the command would start one).
pub fn guard(socket: &Path, namespace: Option<&str>, allow: bool, reaches: bool) -> Result<()> {
    #[cfg(windows)]
    {
        let _ = (socket, namespace, allow, reaches);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let by =
            namespace.map(|_| ns::ENV).or_else(|| std::env::var_os("SIMEE_STATE_DIR").filter(|v| !v.is_empty()).map(|_| "SIMEE_STATE_DIR"));
        let default: std::path::PathBuf = std::env::temp_dir().join("simee.sock");
        if !reaches && !socket.exists() {
            return Ok(());
        }
        ns::guard(by, socket, &default, allow).map_err(anyhow::Error::msg)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn a(v: &[&str]) -> Vec<OsString> {
        v.iter().map(Into::into).collect()
    }

    #[test]
    fn the_flag_beats_the_environment_and_stops_at_double_dash() {
        assert_eq!(requested(&a(&["simee", "--namespace", "x", "devices"]), Some("e".into())), Some("x".into()));
        assert_eq!(requested(&a(&["simee", "--namespace=y"]), None), Some("y".into()));
        assert_eq!(requested(&a(&["simee", "devices"]), Some("e".into())), Some("e".into()));
        assert_eq!(requested(&a(&["simee", "--", "--namespace", "x"]), None), None);
        assert_eq!(requested(&a(&["simee"]), Some("".into())), None);
    }

    #[test]
    fn allow_shared_by_flag_or_environment() {
        assert!(allow_shared(&a(&["simee", "--allow-shared"]), None));
        assert!(allow_shared(&a(&["simee"]), Some("1".into())));
        assert!(!allow_shared(&a(&["simee"]), Some("0".into())));
        assert!(!allow_shared(&a(&["simee", "--", "--allow-shared"]), None));
    }

    #[test]
    fn two_namespaces_claim_different_blocks_and_keep_them() {
        let tmp = std::env::temp_dir().join(format!("simee-ns-test-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let x = claim_ports("job-a", &tmp).unwrap();
        let y = claim_ports("job-b", &tmp).unwrap();
        assert_ne!(x, y);
        assert_eq!(claim_ports("job-a", &tmp).unwrap(), x, "a namespace keeps its block");
        // A name whose preferred block is job-a's moves on while job-a's claim is young.
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
