//! The host config (#4280): `--config PATH` of `simee serve` and `simee mcp`, and `simee config
//! check|apply`. The file and what applying it changes are `sim_core::host_config`'s; this reads
//! it, puts its settings under the flags and environment, and calls `pool_set`, `pool_delete` and
//! `farm_ceiling`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use sim_core::host_config::{APPLIED, Applied, HostConfig, parse, pool_args, pool_changes};

/// Where a host's config is by default.
pub const DEFAULT_PATH: &str = "/etc/simee/host.toml";

/// How long a server waits before it first tries again what an apply couldn't do: a pool pass held a
/// pool to delete for a moment. Each further wait is twice as long, up to [`RETRY`].
const FIRST_RETRY: Duration = Duration::from_secs(2);

/// The longest wait before another try, for what takes longer (a pool to delete with a member in use).
const RETRY: Duration = Duration::from_secs(30);

#[derive(clap::Subcommand, Clone, Debug)]
pub enum ConfigAction {
    /// Read the file and say what is wrong with it; changes nothing.
    Check {
        #[arg(default_value = DEFAULT_PATH)]
        path: PathBuf,
    },
    /// Make the declared pools and ceilings the host's, and remove the ones an earlier apply made
    /// that the file no longer names. A pool with a device in use is left alone and named under
    /// `failed`; settings that need a restart are named under `restart`. Run it as the user the
    /// service runs as.
    Apply {
        #[arg(default_value = DEFAULT_PATH)]
        path: PathBuf,
    },
}

/// `call`s a method in this process or a server.
type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value, String>;

/// The config at `path`, with every value checked that a server would refuse at its start.
pub fn load(path: &Path) -> Result<HostConfig> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    checked(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

fn checked(text: &str) -> Result<HostConfig, String> {
    let c = parse(text)?;
    for (key, p) in [
        ("state_dir", &c.state_dir),
        ("cache_dir", &c.cache_dir),
        ("download_dir", &c.download_dir),
        ("run_dir", &c.run_dir),
        ("avd_dir", &c.avd_dir),
        ("android_sdk_dir", &c.android_sdk_dir),
        ("ios_device_set", &c.ios_device_set),
        ("xcode_dir", &c.xcode_dir),
        ("socket", &c.socket),
        ("logging.file", &c.log_file),
    ] {
        if let Some(p) = p.as_ref().filter(|p| !p.is_absolute()) {
            return Err(format!("`{key}` is {}; use an absolute path", p.display()));
        }
    }
    if let Some(t) = &c.mcp.toolsets {
        sim_mcp::Toolsets::parse(&t.join(",")).map_err(|e| format!("`mcp.toolsets`: {e}"))?;
    }
    if let Some(addr) = &c.mcp.http {
        sim_mcp::http::parse_bind(addr).map_err(|e| format!("`mcp.http`: {e}"))?;
    }
    Ok(c)
}

/// [`load`], with the file's settings under the environment's: when the file sets a variable the
/// caller left unset, this command runs again with it.
pub fn enter(path: &Path) -> Result<HostConfig> {
    let config = load(path)?;
    let vars = config.env(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    if !vars.is_empty() {
        match crate::namespace::rerun_with(vars, "with the host config's settings")? {}
    }
    Ok(config)
}

/// `simee config check|apply`.
pub fn run(action: &ConfigAction, out: &mut dyn std::io::Write) -> Result<()> {
    let path = match action {
        ConfigAction::Check { path } => {
            let c = load(path)?;
            writeln!(out, "{}: ok ({} pools, {} goldens)", path.display(), c.pools.len(), c.goldens.len())?;
            return Ok(());
        }
        ConfigAction::Apply { path } => path,
    };
    let config = enter(path)?;
    let state = state()?;
    // What each server here started with; with none recorded, every such setting waits for a start.
    let started: Vec<HostConfig> = ["serve", "mcp"]
        .iter()
        .filter_map(|name| std::fs::read_to_string(started_path(&state, name)).ok())
        .filter_map(|text| parse(&text).ok())
        .collect();
    let mut report = apply(&config, &state, &mut in_process())?;
    let mut restart: Vec<&str> = if started.is_empty() {
        config.restart_changes(&HostConfig::default())
    } else {
        started.iter().flat_map(|s| config.restart_changes(s)).collect()
    };
    restart.sort_unstable();
    restart.dedup();
    report["restart"] = json!(restart);
    writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
    let failed = report["failed"].as_array().map_or(0, Vec::len);
    anyhow::ensure!(failed == 0, "{failed} changes couldn't be made; apply again once what `failed` names is resolved");
    Ok(())
}

fn state() -> Result<PathBuf> {
    sim_api::state_dir().context("no state directory: set `state_dir` in the file, or SIMEE_STATE_DIR")
}

/// The copy of the file that server `name` (`serve` or `mcp`) started with.
fn started_path(state: &Path, name: &str) -> PathBuf {
    state.join("host").join(format!("{name}.toml"))
}

fn in_process() -> impl FnMut(&str, Value) -> Result<Value, String> {
    let mut session = sim_api::Session::default();
    move |method, params| sim_api::call_method(&mut session, method, &params)
}

/// The pool files under `state`, by name; one that can't be read is `null`, so it is written again.
fn present(state: &Path) -> Vec<(String, Value)> {
    std::fs::read_dir(state.join("broker").join("pools"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.strip_suffix(".json")?.to_owned();
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            Some((name, serde_json::from_str(&text).unwrap_or_default()))
        })
        .collect()
}

fn write(path: &Path, text: &str) -> Result<()> {
    let dir = path.parent().context("a file in a directory")?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, path))
        .with_context(|| format!("writing {}", path.display()))
}

/// Makes the host's pools and ceilings the file's. Only a pool or a cap an earlier apply made is
/// removed; one made by hand is named under `kept`. `pool_delete` refuses a pool with a device in
/// use, which stays recorded, so the next apply tries again.
fn apply(config: &HostConfig, state: &Path, call: Call<'_>) -> Result<Value> {
    let record = state.join(APPLIED);
    let was: Applied = std::fs::read_to_string(&record).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut now =
        Applied { pools: config.pools.iter().map(|p| p.name.clone()).collect(), goldens: config.goldens.clone(), ..Applied::default() };
    let (mut set, mut deleted, mut kept, mut failed) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());

    // The ceilings first: a pool must not fill past one the same file sets.
    let caps = config.farm_ceiling_args().unwrap_or_default();
    now.ceilings = caps.as_object().into_iter().flatten().map(|(k, _)| k.clone()).collect();
    if let Some(args) = config.ceiling_changes(&was)
        && let Err(e) = call("farm_ceiling", args)
    {
        failed.push(format!("farm_ceiling: {e}"));
        now.ceilings.extend(was.ceilings.iter().filter(|k| caps.get(k.as_str()).is_none()).cloned());
    }
    let changes = pool_changes(&config.pools, &present(state));
    for pool in &changes.set {
        match call("pool_set", pool_args(pool)) {
            Ok(_) => set.push(pool.name.clone()),
            Err(e) => failed.push(format!("pool_set {}: {e}", pool.name)),
        }
    }
    for name in changes.delete {
        if !was.pools.contains(&name) {
            kept.push(name);
            continue;
        }
        match call("pool_delete", json!({"name": name, "confirm": true})) {
            Ok(_) => deleted.push(name),
            Err(e) => {
                failed.push(format!("pool_delete {name}: {e}"));
                now.pools.push(name);
            }
        }
    }
    write(&record, &serde_json::to_string_pretty(&now)?)?;
    Ok(json!({
        "pools": {"set": set, "deleted": deleted, "kept": kept},
        "ceilings": config.farm_ceiling_args(),
        "goldens": config.goldens,
        "failed": failed,
    }))
}

/// Applies `config` for a server about to serve, then again at each SIGHUP (the file as it is
/// then) and, waiting up to [`RETRY`], while something it asks for couldn't be done. Settings only a restart
/// takes are named in the log. `name` is `serve` or `mcp`.
pub fn keep_applied(name: &'static str, path: &Path, config: &HostConfig) -> Result<()> {
    let state = state()?;
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    write(&started_path(&state, name), &text)?;
    let (hangup, hangups) = channel();
    let keep = hangup.clone();
    sim_api::shutdown::on_hangup(move || {
        let _ = hangup.send(());
    })
    .context("watching SIGHUP")?;
    let mut pending = applied(config, &state);
    let (path, started) = (path.to_owned(), config.clone());
    std::thread::Builder::new()
        .name("simee-host-config".into())
        .spawn(move || {
            // Its own sender keeps the channel open where there is no SIGHUP.
            let _keep = keep;
            let mut current = started.clone();
            let mut wait = FIRST_RETRY;
            loop {
                match hangups.recv_timeout(wait) {
                    Ok(()) => match load(&path) {
                        Ok(c) => {
                            say(&format!("simee: read {} again", path.display()));
                            let restart = c.restart_changes(&started);
                            if !restart.is_empty() {
                                say(&format!("simee: {} changed: restart the service for that", restart.join(", ")));
                            }
                            current = c;
                            wait = FIRST_RETRY;
                        }
                        Err(e) => {
                            sim_core::serve_log::error("simee", &format!("simee: the host config is left as it was: {e:#}"));
                            continue;
                        }
                    },
                    Err(RecvTimeoutError::Timeout) if pending => wait = RETRY.min(wait * 2),
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                // Counted as a call, so a shutdown waits for it; none starts during one.
                let Some(_call) = sim_api::shutdown::enter() else { return };
                pending = applied(&current, &state);
            }
        })
        .context("starting the host config's thread")?;
    Ok(())
}

fn say(line: &str) {
    sim_core::serve_log::info("simee", line);
}

/// [`apply`] in this process, logged; whether something is left to try again.
fn applied(config: &HostConfig, state: &Path) -> bool {
    let (failed, line) = match apply(config, state, &mut in_process()) {
        Ok(r) => (r["failed"].as_array().is_some_and(|f| !f.is_empty()), r.to_string()),
        Err(e) => (true, format!("{e:#}")),
    };
    let line = format!("simee: applied the host config: {line}");
    if failed {
        sim_core::serve_log::warn("simee", &line)
    } else {
        say(&line)
    }
    failed
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// `pool_set` and `pool_delete` on files alone; pool `busy` can't be deleted.
    fn fake<'a>(state: &'a Path, calls: &'a mut Vec<(String, Value)>) -> impl FnMut(&str, Value) -> Result<Value, String> + 'a {
        move |method, p| {
            calls.push((method.to_owned(), p.clone()));
            let file = |p: &Value| state.join(format!("broker/pools/{}.json", p["name"].as_str().unwrap()));
            match method {
                "pool_set" => write(&file(&p), &p.to_string()).map_err(|e| e.to_string())?,
                "pool_delete" if p["name"] == "busy" => return Err("d1 is leased by s-1".into()),
                "pool_delete" => std::fs::remove_file(file(&p)).unwrap(),
                _ => {}
            }
            Ok(Value::Null)
        }
    }

    fn pool(name: &str) -> String {
        format!("[[pools]]\nname = \"{name}\"\nplatform = \"android\"\nmax = 1\n")
    }

    #[test]
    fn an_apply_removes_only_what_an_earlier_one_made_and_never_a_pool_in_use() {
        let state = sim_core::scratch::Scratch::new("host-apply");
        write(&state.join("broker/pools/hand.json"), r#"{"platform":"ios"}"#).unwrap();
        let mut calls = Vec::new();
        let first =
            checked(&format!("goldens = [\"android-36\"]\n[ceilings]\ntotal = 3\nios = 1\n{}{}", pool("busy"), pool("ci"))).unwrap();
        let r = apply(&first, &state, &mut fake(&state, &mut calls)).unwrap();
        assert_eq!(r["pools"], json!({"set": ["busy", "ci"], "deleted": [], "kept": ["hand"]}));
        assert_eq!(calls[0], ("farm_ceiling".to_owned(), json!({"ceiling": 3, "ios": 1})), "the ceiling before the pools");

        // The same file again sets no pool.
        calls.clear();
        assert_eq!(apply(&first, &state, &mut fake(&state, &mut calls)).unwrap()["pools"]["set"], json!([]));
        assert!(calls.iter().all(|(m, _)| m == "farm_ceiling"), "{calls:?}");

        // Both pools and the iOS cap are gone from the file.
        calls.clear();
        let second = checked("[ceilings]\ntotal = 3").unwrap();
        let r = apply(&second, &state, &mut fake(&state, &mut calls)).unwrap();
        assert_eq!(r["pools"], json!({"set": [], "deleted": ["ci"], "kept": ["hand"]}));
        assert_eq!(r["failed"], json!(["pool_delete busy: d1 is leased by s-1"]));
        assert_eq!(calls[0].1, json!({"ceiling": 3, "ios": 0}));
        // `busy` is still the config's to delete, at the next apply.
        calls.clear();
        apply(&second, &state, &mut fake(&state, &mut calls)).unwrap();
        assert!(calls.iter().any(|(m, p)| m == "pool_delete" && p["name"] == "busy"), "{calls:?}");
        assert!(state.join("broker/pools/hand.json").exists());
    }

    #[test]
    fn a_value_the_server_would_refuse_is_refused_when_the_file_is_read() {
        for (text, what) in [
            ("state_dir = \"var/simee\"", "state_dir"),
            ("run_dir = \"run\"", "run_dir"),
            ("[mcp]\ntoolsets = [\"nope\"]", "mcp.toolsets"),
            ("[mcp]\nhttp = \"nowhere\"", "mcp.http"),
        ] {
            let e = checked(text).unwrap_err();
            assert!(e.contains(what), "{e}");
        }
        assert_eq!(checked("").unwrap(), HostConfig::default());
    }
}
