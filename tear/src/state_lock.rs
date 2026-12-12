//! `state-lock`: `sim_android::StateLock` (`crates/sim-android/src/lib.rs`), the `<file>.lock`
//! that serializes saves of a state file (park records, links, cameras, AVD renames).
//!
//! This model found #3261 against the lock-file design (a 30 s staleness clock, and a `Drop` that
//! removed whatever file was there); #3301 made it an `flock`. It now guards that design: three
//! workers take and release the real lock, and two takes in one step race on real OS threads.
//!
//! Invariant `one-holder`: two workers never hold the lock at once.
//!
//! `--plant-bug` takes by opening the lock file without locking it, so two racing takes both get it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_android::StateLock;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const FILE: &str = "links.json";
const WORKERS: [&str; 3] = ["a", "b", "c"];
const BUG: &str = "take-without-lock";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Take { w: String },
    Release { w: String },
}

/// A holder's guard, kept only to be dropped: the real lock, or the planted bug's open file.
type Guard = Box<dyn std::any::Any + Send>;

pub struct Saves {
    dir: PathBuf,
    planted: bool,
    held: Mutex<BTreeMap<String, Guard>>,
}

pub struct SavesHost;

impl Host for SavesHost {
    type App = Saves;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Saves, Failure> {
        // A directory of this trial's own.
        static TRIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = PathBuf::from(&ctx.data_dir).join(format!("state-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(Saves { dir, planted: ctx.bug.as_deref() == Some(BUG), held: Mutex::default() })
    }

    fn act(&self, app: &mut Saves, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Take { w } => take(app, &w),
            Act::Release { w } => {
                drop(held(app).remove(&w));
                json!({ "released": true })
            }
        })
    }

    /// Two takes in one step race on real threads, as two connections' saves do.
    fn round(&self, app: &mut Saves, actions: Vec<Act>, ctx: &HostCtx) -> Result<Vec<Value>, Failure> {
        if let [Act::Take { w: a }, Act::Take { w: b }] = actions.as_slice() {
            if a == b {
                // One worker can't take twice at once: the second is the same call.
                return Ok(vec![take(app, a), json!({ "dup": true })]);
            }
            return Ok(race(app, [a, b]));
        }
        actions.into_iter().map(|a| self.act(app, a, ctx)).collect()
    }

    fn observe(&self, app: &Saves, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "held": held(app).keys().cloned().collect::<Vec<_>>() }))
    }
}

fn held(app: &Saves) -> std::sync::MutexGuard<'_, BTreeMap<String, Guard>> {
    app.held.lock().unwrap_or_else(|e| e.into_inner())
}

/// `StateLock::take`, or with the planted bug the lock file opened and never locked.
fn take_lock(dir: &std::path::Path, planted: bool) -> Result<Guard, String> {
    if !planted {
        return StateLock::take(dir, FILE).map(|l| Box::new(l) as Guard);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{FILE}.lock"));
    std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(path).map(|f| Box::new(f) as Guard).map_err(|e| e.to_string())
}

fn take(app: &Saves, w: &str) -> Value {
    match take_lock(&app.dir, app.planted) {
        Ok(lock) => {
            held(app).insert(w.to_owned(), lock);
            json!({ "took": true })
        }
        Err(e) => json!({ "took": false, "error": e }),
    }
}

/// Two takes at once. The first to get the lock keeps it until the other gets it too (both hold
/// it: `overlap`) or 300 ms pass; then it lets go, so the other's wait ends at its next poll.
fn race(app: &Saves, who: [&String; 2]) -> Vec<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        for (i, _) in who.iter().enumerate() {
            let tx = tx.clone();
            let (dir, planted) = (&app.dir, app.planted);
            s.spawn(move || {
                let _ = tx.send((i, take_lock(dir, planted)));
            });
        }
        drop(tx);
        let mut out = vec![json!({ "took": false }); 2];
        let Ok((first, r1)) = rx.recv() else { return out };
        let second = 1 - first;
        let Ok(l1) = r1 else {
            if let Ok((_, Ok(l2))) = rx.recv() {
                held(app).insert(who[second].clone(), l2);
                out[second] = json!({ "took": true });
            }
            return out;
        };
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok((_, Ok(l2))) => {
                drop(l1);
                held(app).insert(who[second].clone(), l2);
                out[first] = json!({ "took": true, "overlap": true, "let_go": true });
                out[second] = json!({ "took": true, "overlap": true });
            }
            Ok((_, Err(e))) => {
                held(app).insert(who[first].clone(), l1);
                out[first] = json!({ "took": true });
                out[second] = json!({ "took": false, "error": e });
            }
            Err(_) => {
                drop(l1);
                out[first] = json!({ "took": true, "let_go": true });
                if let Ok((_, Ok(l2))) = rx.recv() {
                    held(app).insert(who[second].clone(), l2);
                    out[second] = json!({ "took": true });
                }
            }
        }
        out
    })
}

pub struct StateLockTest;

impl Test for StateLockTest {
    /// Who holds the lock, as the replies said.
    type State = Vec<String>;
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "state-lock".into(),
            description: Some("sim_android::StateLock: takes, releases and racing takes".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["saves".into()],
            concurrency: Some(2),
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("saves", SavesHost)
    }

    fn state(&self) -> Vec<String> {
        Vec::new()
    }

    fn choices(&self, w: &World<'_, Vec<String>>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for who in WORKERS {
            if w.state.iter().any(|h| h == who) {
                c.push(Choice::exact(Act::Release { w: who.into() }).weight(2));
            } else if w.state.is_empty() {
                // A take of a held lock waits 10 s: offered only while it is free.
                c.push(Choice::exact(Act::Take { w: who.into() }).weight(2));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, Vec<String>>, action: Act) -> Result<(), Failure> {
        if let Act::Release { w: who } = &action {
            w.state.retain(|h| h != who);
        }
        w.send("saves", action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Vec<String>>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        if reply["dup"] == json!(true) {
            return Ok(());
        }
        if reply["overlap"] == json!(true) {
            return Err(Failure::assert("one-holder", "two racing takes both got the lock and held it at once"));
        }
        if let Ok(Act::Take { w: who }) = sent.decode::<Act>()
            && reply["took"] == json!(true)
            && reply["let_go"] != json!(true)
        {
            if !w.state.is_empty() {
                return Err(Failure::assert("one-holder", format!("{who} took the lock while {:?} held it", w.state)));
            }
            w.state.push(who);
        }
        Ok(())
    }
}
