//! `farm`: sim-host's cross-process boot queue (`crates/sim-host/src/farm.rs`, `Farm`, `Ticket`,
//! `hold_for_queue`, `apply_ceiling`), several `Farm` handles over one directory standing in for
//! simee processes (a `flock` belongs to the open file description, so handles in one process
//! exclude each other as processes do).
//!
//! Three processes, `0..3`, each holding at most one ticket. Actions: `Join`, `Drop` (a clean
//! exit: the ticket's files go), `Kill` (the holder dies: the kernel drops its lock and the text
//! stays, or, with `keep_text` false, a death between taking the lock and writing the text leaves
//! a lock file alone; the seam is `sim-host`'s `tear` feature), `Boot` (the host loop of
//! `crates/sim-api/src/farm.rs`: admit through `hold_for_queue` and `apply_ceiling`, and only then
//! `Ticket::booting`; the device it starts keeps running after its ticket goes), `Stop` (a device
//! ends), `Ceiling` (set or clear it, read it back), `Wait` (time passes) and `Queue`
//! (read the order).
//!
//! Invariants: `fifo`: the boots ahead of a ticket are the live ones that joined before it, in
//! order, and only the head boots; `dead-swept`: after a read of the queue the directory holds
//! exactly the live tickets' files (a dead holder's text and lock file are gone, a live one's
//! stay); `seq-unique`: a new ticket's number is higher than every ticket and lock file present;
//! `ceiling`: a boot the host loop starts never makes more devices run than the ceiling.
//! The `farm-ceiling` test is the same model with its own planted bug.
//!
//! `--plant-bug`: `farm` (`sweep-by-age`) sweeps a ticket by its text's age (20 ms) instead of by
//! its lock; `farm-ceiling` (`ignore-ceiling`) makes `apply_ceiling` admit anything.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_host::admission::{HostState, Item, Limits, Profile, admit, seed};
use sim_host::farm::{self, Entry, Farm, Ticket, tear as seam};
use sim_host::verdict::{Decision, Verdict};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "sweep-by-age";
const CEILING_BUG: &str = "ignore-ceiling";
const PROCS: u8 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Join { proc: u8 },
    Drop { proc: u8 },
    Kill { proc: u8, keep_text: bool },
    Boot { proc: u8 },
    Stop { proc: u8 },
    Ceiling { n: u8 },
    Wait,
    Queue,
}

pub struct Farms {
    dir: PathBuf,
    farm: Farm,
    tickets: [Option<Ticket>; PROCS as usize],
    /// Processes whose boot the host loop started and that still hold their ticket.
    booting: BTreeSet<u8>,
    /// Devices running on the host: they outlive their ticket, until a `Stop`.
    devices: BTreeSet<u8>,
}

fn io(e: std::io::Error) -> Failure {
    Failure::assert("io", e.to_string())
}

fn calm() -> HostState {
    HostState {
        cpus: 16,
        load1: Some(sim_host::Steady::new(1.0)),
        idle_pct: None,
        memory_total_bytes: Some(64 << 30),
        memory_available_bytes: None,
        memory_free_pct: Some(80.0),
        now: Decision { verdict: Verdict::Admit, reason: String::new(), reasons: Vec::new(), load_limit: 24.0 },
        basis: None,
    }
}

/// The ticket and lock file numbers in the directory: (texts, locks).
fn files(dir: &std::path::Path) -> Result<(Vec<u64>, Vec<u64>), Failure> {
    let (mut texts, mut locks) = (Vec::new(), Vec::new());
    for e in std::fs::read_dir(dir).map_err(io)? {
        let name = e.map_err(io)?.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("ticket-") else { continue };
        match rest.strip_suffix(".lock") {
            Some(n) => locks.extend(n.parse::<u64>().ok()),
            None => texts.extend(rest.parse::<u64>().ok()),
        }
    }
    texts.sort_unstable();
    locks.sort_unstable();
    Ok((texts, locks))
}

fn proc_of(devices: &[String]) -> Option<u64> {
    devices.first()?.strip_prefix('p')?.parse().ok()
}

pub struct FarmHost;

impl Host for FarmHost {
    type App = Farms;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Farms, Failure> {
        static TRIAL: AtomicU64 = AtomicU64::new(0);
        let n = TRIAL.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(&ctx.data_dir).join(format!("farm-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(io)?;
        seam::SWEEP_BY_AGE.store(ctx.bug.as_deref() == Some(BUG), Ordering::Relaxed);
        seam::IGNORE_CEILING.store(ctx.bug.as_deref() == Some(CEILING_BUG), Ordering::Relaxed);
        Ok(Farms { farm: Farm::at(&dir), dir, tickets: Default::default(), booting: BTreeSet::new(), devices: BTreeSet::new() })
    }

    fn act(&self, app: &mut Farms, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Join { proc } => {
                let (texts, locks) = files(&app.dir)?;
                let before = texts.iter().chain(&locks).copied().max().unwrap_or(0);
                let entry = Entry {
                    pid: std::process::id(),
                    method: "boot".into(),
                    subject: "1 more Android phone device".into(),
                    devices: vec![format!("p{proc}")],
                };
                // Each process opens its own handle on the directory.
                let t = Farm::at(&app.dir).join(entry).map_err(io)?;
                app.tickets[usize::from(proc)] = Some(t);
                let (texts, _) = files(&app.dir)?;
                // The new ticket is numbered after every other, so it is the last text.
                let seq = texts.last().copied();
                json!({ "before": before, "seq": seq })
            }
            Act::Drop { proc } => {
                app.booting.remove(&proc);
                drop(app.tickets[usize::from(proc)].take());
                json!({})
            }
            Act::Kill { proc, keep_text } => {
                app.booting.remove(&proc);
                if let Some(t) = app.tickets[usize::from(proc)].take() {
                    t.crash(keep_text);
                }
                json!({})
            }
            Act::Boot { proc } => {
                let Some(t) = app.tickets[usize::from(proc)].as_mut() else { return Ok(json!({ "booted": false })) };
                if app.booting.contains(&proc) || app.devices.contains(&proc) {
                    return Ok(json!({ "booted": false }));
                }
                let ahead = t.ahead().map_err(io)?;
                let item =
                    Item { platform: Platform::Android, form_factor: Some(FormFactor::Phone), profile: Profile::Default, vcpus: None };
                let mut a = admit(&calm(), &[item], 1, seed, &Limits::default());
                farm::hold_for_queue(&mut a, &ahead);
                let ceiling = app.farm.ceiling().map_err(io)?;
                if let Some(c) = ceiling {
                    farm::apply_ceiling(&mut a, app.devices.len(), c);
                }
                let booted = a.verdict == Verdict::Admit;
                if booted {
                    t.booting().map_err(io)?;
                    app.booting.insert(proc);
                    app.devices.insert(proc);
                }
                let ahead: Vec<u64> = ahead.iter().filter_map(|q| proc_of(&q.devices)).collect();
                json!({ "booted": booted, "ahead": ahead, "running": app.devices.len(), "ceiling": ceiling })
            }
            Act::Stop { proc } => {
                app.devices.remove(&proc);
                json!({})
            }
            Act::Ceiling { n } => {
                app.farm.set_ceiling((n > 0).then_some(usize::from(n))).map_err(io)?;
                json!({ "ceiling": app.farm.ceiling().map_err(io)? })
            }
            Act::Wait => {
                std::thread::sleep(std::time::Duration::from_millis(seam::STALE_MS as u64 + 10));
                json!({})
            }
            Act::Queue => {
                let q = app.farm.queue().map_err(io)?;
                let order: Vec<u64> = q.iter().filter_map(|q| proc_of(&q.devices)).collect();
                let (texts, locks) = files(&app.dir)?;
                json!({ "order": order, "texts": texts, "locks": locks })
            }
        })
    }
}

#[derive(Default, Serialize)]
pub struct Model {
    /// Live holders, in the order they joined, with their ticket numbers.
    live: Vec<(u8, u64)>,
}

/// The model, twice: one id per planted bug.
pub struct FarmTest {
    pub ceiling: bool,
}

impl Test for FarmTest {
    type State = Model;
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: if self.ceiling { "farm-ceiling" } else { "farm" }.into(),
            description: Some("sim-host's boot queue over one directory: joins, holders that die, the ceiling".into()),
            max_steps: Some(12),
            bug: Some(if self.ceiling { CEILING_BUG } else { BUG }.into()),
            hosts: vec!["farm".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("farm", FarmHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Act>> {
        let mut c = vec![Choice::exact(Act::Queue).weight(3), Choice::exact(Act::Wait)];
        for proc in 0..PROCS {
            if w.state.live.iter().any(|(p, _)| *p == proc) {
                c.push(Choice::exact(Act::Drop { proc }));
                c.push(Choice::exact(Act::Kill { proc, keep_text: true }).weight(2));
                c.push(Choice::exact(Act::Kill { proc, keep_text: false }));
                c.push(Choice::exact(Act::Boot { proc }).weight(4));
            } else {
                c.push(Choice::exact(Act::Join { proc }).weight(3));
            }
        }
        for proc in 0..PROCS {
            c.push(Choice::exact(Act::Stop { proc }));
        }
        for n in 0..4 {
            c.push(Choice::exact(Act::Ceiling { n }).weight(if n == 0 { 1 } else { 3 }));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Act) -> Result<(), Failure> {
        match &action {
            Act::Drop { proc } | Act::Kill { proc, .. } => w.state.live.retain(|(p, _)| p != proc),
            _ => {}
        }
        w.send("farm", action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Model>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let fail = |name: &str, msg: String| Err(Failure::assert(name, msg));
        let live: Vec<u64> = w.state.live.iter().map(|(p, _)| u64::from(*p)).collect();
        match sent.decode::<Act>() {
            Ok(Act::Join { proc }) => {
                let (before, seq) = (reply["before"].as_u64().unwrap_or(0), reply["seq"].as_u64());
                let Some(seq) = seq else { return fail("seq-unique", "a join left no ticket file".into()) };
                if seq <= before {
                    return fail("seq-unique", format!("a new ticket got {seq}, but the directory held a file numbered {before}"));
                }
                w.state.live.push((proc, seq));
            }
            Ok(Act::Boot { proc }) if reply["booted"] == json!(true) => {
                let expected: Vec<u64> = live.iter().copied().take_while(|p| *p != u64::from(proc)).collect();
                let ahead: Vec<u64> = reply["ahead"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
                if !ahead.is_empty() {
                    return fail("fifo", format!("proc {proc} booted with {ahead:?} ahead of it"));
                }
                if !expected.is_empty() {
                    return fail("fifo", format!("proc {proc} booted though live {expected:?} joined before it (the queue lost them)"));
                }
                let (running, ceiling) = (reply["running"].as_u64().unwrap_or(0), reply["ceiling"].as_u64());
                if let Some(c) = ceiling.filter(|c| running > *c) {
                    return fail("ceiling", format!("{running} devices run after a boot admitted under a ceiling of {c}"));
                }
            }
            Ok(Act::Ceiling { n }) => {
                let want = (n > 0).then_some(u64::from(n));
                if reply["ceiling"].as_u64() != want {
                    return fail("ceiling", format!("set {n}, read back {}", reply["ceiling"]));
                }
            }
            Ok(Act::Queue) => {
                let order: Vec<u64> = reply["order"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
                if order != live {
                    let name = if order.iter().all(|p| live.contains(p)) && live.iter().all(|p| order.contains(p)) {
                        "fifo"
                    } else {
                        "dead-swept"
                    };
                    return fail(name, format!("the queue reads {order:?}, the live holders in join order are {live:?}"));
                }
                let mut want: Vec<u64> = w.state.live.iter().map(|(_, s)| *s).collect();
                want.sort_unstable();
                for (kind, got) in [("text", &reply["texts"]), ("lock", &reply["locks"])] {
                    let got: Vec<u64> = got.as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
                    if got != want {
                        return fail(
                            "dead-swept",
                            format!("after a read the directory holds {kind} files {got:?}, the live tickets are {want:?}"),
                        );
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
