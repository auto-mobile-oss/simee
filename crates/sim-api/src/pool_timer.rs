//! The pool pass on a timer (#4280): in a long-running server (`simee serve`, `simee mcp`), `pool_run`
//! over every pool, so declared pools fill and stay warm with no outside caller. Several servers can
//! run it at once: each pool's pass lock lets one of them work, and the others skip that pool.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::methods::Session;

/// How long between two passes.
const EVERY: Duration = Duration::from_secs(30);

/// Starts the timer, once per process. A host with no pool reads one directory a pass.
pub fn run_pools() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("simee-pools".into()).spawn(|| {
            let mut said = Vec::new();
            loop {
                let has_pools = crate::state_dir().is_some_and(|d| any(&d));
                // Counted as a call in flight, so a shutdown waits for the pass to reach a safe point.
                if has_pools && let Some(_call) = crate::shutdown::enter() {
                    let r = crate::pool_runner::call(&mut Session::default(), "pool_run", &json!({}));
                    let (lines, now) = report(r, &said);
                    lines.iter().for_each(|l| sim_core::serve_log::info("sim_api", l));
                    said = now;
                }
                if crate::shutdown::shutting_down() {
                    return;
                }
                std::thread::sleep(EVERY);
            }
        });
        if let Err(e) = spawned {
            sim_core::serve_log::warn("sim_api", &format!("simee: the pool timer can't start ({e}): run pool_run yourself"));
        }
    });
}

/// Whether a pool is declared under state directory `state`.
fn any(state: &Path) -> bool {
    std::fs::read_dir(state.join("broker").join("pools"))
        .is_ok_and(|d| d.flatten().any(|e| e.path().extension().is_some_and(|x| x == "json")))
}

/// What to log of a pass, and the errors it had: what it booted or removed each time, an error only
/// when the pass before (`said`) didn't have it, and nothing for a pool another server is running.
fn report(result: Result<Value, String>, said: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut done, mut errors) = (Vec::new(), Vec::new());
    match result {
        Err(e) => errors.push(format!("simee: the pool pass failed: {e}")),
        Ok(v) => {
            for pass in v["passes"].as_array().into_iter().flatten() {
                let pool = pass["pool"].as_str().unwrap_or_default();
                for what in ["created", "booted", "removed", "quarantined"] {
                    let ids: Vec<&str> = pass[what].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    if !ids.is_empty() {
                        done.push(format!("simee: pool `{pool}` {what} {}", ids.join(", ")));
                    }
                }
                let failed = pass["failed"].as_array().into_iter().flatten().filter_map(|f| f["error"].as_str());
                let listed = pass["errors"].as_array().into_iter().flatten().filter_map(Value::as_str);
                let whole = pass["error"].as_str().filter(|e| !e.contains("is busy: another pool_run"));
                errors.extend(whole.into_iter().chain(failed).chain(listed).map(|e| format!("simee: pool `{pool}`: {e}")));
            }
        }
    }
    done.extend(errors.iter().filter(|e| !said.contains(e)).cloned());
    (done, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_logs_what_changed_and_each_error_once() {
        let pass = json!({"passes": [
            {"pool": "a", "booted": ["d1", "d2"], "removed": [], "failed": [{"device": "d3", "error": "no disk"}], "errors": ["devices: x"]},
            {"pool": "b", "error": "pool `b` is busy: another pool_run holds /x/b.lock"},
        ]});
        let (lines, said) = report(Ok(pass.clone()), &[]);
        assert_eq!(lines, ["simee: pool `a` booted d1, d2", "simee: pool `a`: no disk", "simee: pool `a`: devices: x"]);
        assert_eq!(report(Ok(pass), &said).0, ["simee: pool `a` booted d1, d2"]);
        assert_eq!(report(Err("no state".into()), &[]).0, ["simee: the pool pass failed: no state"]);
        assert_eq!(report(Ok(json!({"passes": []})), &said), (vec![], vec![]));
    }

    #[test]
    fn only_a_pool_file_starts_a_pass() {
        let state = sim_core::scratch::Scratch::new("pool-timer");
        assert!(!any(&state));
        let pools = state.join("broker/pools");
        std::fs::create_dir_all(&pools).expect("dir");
        std::fs::write(pools.join("p.json.tmp"), "").expect("tmp");
        assert!(!any(&state));
        std::fs::write(pools.join("p.json"), "{}").expect("pool");
        assert!(any(&state));
    }
}
