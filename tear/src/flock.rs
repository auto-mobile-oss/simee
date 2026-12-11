//! `instance-lock`: an AVD's `simee/instance.lock` (an `flock`) as simee's call sites take and
//! let go of it, with a child process forked by another thread in between.
//!
//! A `flock` belongs to the open file description. A child forked while a descriptor is open holds
//! a copy of it until it `exec`s, so a holder that lets go by *closing* its `File` leaves the lock
//! held by the child for that window. Since #3302 every holder lets go through
//! `emu_avd::Unlocking`, which unlocks before the close.
//!
//! Holders, all through the real `emu_avd::Unlocking`:
//! - `erase` (`crates/sim-android/src/state.rs` `Android::erase`), `clone` (`crates/emu-avd/src/lib.rs`
//!   `Env::clone_avd`) and `bundle` (`crates/emu-avd/src/bundle.rs`) take with the real
//!   `emu_avd::try_lock_settled`;
//! - `golden` (`crates/emu-avd/src/golden.rs` `publish`/`apply`) takes with one `try_lock`.
//!
//! The taker checked is emu's boot (`apps/emu/src/instance.rs` `Instance::prepare`: one
//! `try_lock`, "AVD is already running", a binary crate's code, so its two lines are repeated here).
//!
//! Invariants: `refused-only-while-held`: a boot is refused only while some holder really holds
//! the lock; `exclusive`: a boot never succeeds while one does.
//!
//! `--plant-bug` (`release-by-close`) lets holders go by closing a plain `File`, the code before #3260.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;

use emu_avd::Unlocking;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "release-by-close";
const SITES: [&str; 4] = ["erase", "clone", "bundle", "golden"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// `site` takes the lock the way its code does.
    Take { site: String },
    /// `site` lets go: its guard is dropped.
    Let { site: String },
    /// Another thread forks a child (adb, ffmpeg, a shell): it holds a copy of every open descriptor.
    Fork,
    /// The child `exec`s: its close-on-exec copies go.
    Exec,
    /// emu boots the AVD: `File::create` + one `try_lock`, as `Instance::prepare` does.
    Boot,
}

/// A holder's guard: the real one, or the planted bug's plain `File`.
enum Guard {
    Unlocking(Unlocking),
    Plain(File),
}

impl Guard {
    fn file(&self) -> &File {
        match self {
            Guard::Unlocking(u) => &u.0,
            Guard::Plain(f) => f,
        }
    }
}

pub struct Locks {
    path: PathBuf,
    planted: bool,
    held: BTreeMap<String, Guard>,
    child: Vec<File>,
}

pub struct LockHost;

impl Host for LockHost {
    type App = Locks;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Locks, Failure> {
        let dir = PathBuf::from(&ctx.data_dir).join("avd/simee");
        std::fs::create_dir_all(&dir).map_err(|e| Failure::assert("open", e.to_string()))?;
        Ok(Locks { path: dir.join("instance.lock"), planted: ctx.bug.as_deref() == Some(BUG), held: BTreeMap::new(), child: Vec::new() })
    }

    fn act(&self, app: &mut Locks, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let io = |e: std::io::Error| Failure::assert("io", e.to_string());
        Ok(match action {
            Act::Take { site } => {
                let f = File::create(&app.path).map_err(io)?;
                let guard = if app.planted { Guard::Plain(f) } else { Guard::Unlocking(Unlocking(f)) };
                // A settle can't outlast a child that doesn't exec within it, so a lock a copy
                // holds is refused either way; the test offers takes only while nobody holds it.
                let took = if site == "golden" { guard.file().try_lock().is_ok() } else { emu_avd::try_lock_settled(guard.file()) };
                if took {
                    app.held.insert(site, guard);
                }
                json!({ "took": took })
            }
            Act::Let { site } => {
                drop(app.held.remove(&site));
                json!({ "let": true })
            }
            Act::Fork => {
                for g in app.held.values() {
                    app.child.push(g.file().try_clone().map_err(io)?);
                }
                json!({ "copies": app.child.len() })
            }
            Act::Exec => {
                app.child.clear();
                json!({ "copies": 0 })
            }
            Act::Boot => {
                let f = File::create(&app.path).map_err(io)?;
                let took = f.try_lock().is_ok();
                if took {
                    let _ = f.unlock();
                }
                json!({ "took": took })
            }
        })
    }

    fn observe(&self, app: &Locks, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "held": app.held.keys().collect::<Vec<_>>(), "child_copies": app.child.len() }))
    }
}

#[derive(Default, Serialize)]
pub struct Held {
    /// Sites holding the lock now; at most one can.
    sites: Vec<String>,
    /// Whether a forked child is between fork and exec.
    child: bool,
}

pub struct InstanceLockTest;

impl Test for InstanceLockTest {
    type State = Held;
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "instance-lock".into(),
            description: Some("an AVD's instance.lock across its holders, with a fork between take and let-go".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["lock".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("lock", LockHost)
    }

    fn state(&self) -> Held {
        Held::default()
    }

    fn choices(&self, w: &World<'_, Held>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Boot).weight(2)];
        // A site takes only while nobody holds (a settled take of a held lock waits seconds).
        if w.state.sites.is_empty() && !w.state.child {
            c.extend(SITES.iter().map(|s| Choice::exact(Act::Take { site: (*s).into() })));
        }
        c.extend(w.state.sites.iter().map(|s| Choice::exact(Act::Let { site: s.clone() }).weight(2)));
        c.push(if w.state.child { Choice::exact(Act::Exec) } else { Choice::exact(Act::Fork) });
        c
    }

    fn act(&self, w: &mut World<'_, Held>, action: Act) -> Result<(), Failure> {
        match &action {
            Act::Let { site } => w.state.sites.retain(|s| s != site),
            Act::Fork => w.state.child = true,
            Act::Exec => w.state.child = false,
            _ => {}
        }
        w.send("lock", action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Held>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let took = reply["took"].as_bool();
        match sent.decode::<Act>() {
            Ok(Act::Take { site }) if took == Some(true) => w.state.sites.push(site),
            Ok(Act::Boot) if took == Some(false) && w.state.sites.is_empty() => {
                return Err(Failure::assert(
                    "refused-only-while-held",
                    "emu's boot was refused (\"AVD is already running\"), but no site holds the lock (a forked child's copy does)",
                ));
            }
            Ok(Act::Boot) if took == Some(true) && !w.state.sites.is_empty() => {
                return Err(Failure::assert("exclusive", format!("emu booted while {:?} held the lock", w.state.sites)));
            }
            _ => {}
        }
        Ok(())
    }
}
