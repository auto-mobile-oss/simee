//! `redir`: the console's `redir` table (`emu_vmm::net::redirect::Redirects`) served by a real
//! `emu_vmm::net::Nat`, as eth0's is.
//!
//! Actions are what a console client sends: `redir add`, `redir del`, and `Readd`, a `del`
//! followed at once by an `add` of the same port (a client that pipelines both lines, or a
//! script that moves a redirection to another guest port).
//!
//! The model starts the NAT's thread as the virtio-net device's activation does; without it the
//! table's entry is a deleted listener's only owner and every re-add passes.
//!
//! `Reset` is a guest reset: the machine drops its `Nat` and attaches a new one to the same table
//! (a stopped and restarted guest); `ResetAdd` is an `add` racing it on another thread.
//!
//! `--plant-bug` (`reset-without-attach`) leaves a reset's new NAT unattached.
//!
//! Invariants: `add-free-port`: an `add` of a port the table doesn't list, on a port nothing
//! else holds, is `OK` (stock's slirp closes a deleted redirection's socket at once);
//! `del-listed`: a `del` succeeds exactly when the table listed the port; `no-nat-only-if-none`:
//! an `add` answers `NO_NAT` only when no NAT will come: not while a reset is replacing the one it
//! had.

use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use emu_vmm::net::redirect::{AddError, Redirects};
use emu_vmm::net::{Config, Nat};
use emu_vmm::virtio::Doorbell;
use emu_vmm::virtio::net::{Backend, RxReady};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::redir::{Proto, Redir};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "reset-without-attach";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Add { slot: usize, guest: u16 },
    Del { slot: usize },
    Readd { slot: usize, guest: u16 },
    Reset,
    ResetAdd { slot: usize, guest: u16 },
}

pub struct Console {
    table: Arc<Redirects>,
    nat: Mutex<Option<Nat>>,
    /// A reset is between dropping the old NAT and attaching the new one.
    resetting: AtomicBool,
    ports: [u16; 2],
    /// `--plant-bug` (`reset-without-attach`): a reset's new NAT is never attached to the table.
    planted: bool,
}

/// A loopback port nobody holds now.
fn free_port() -> Result<u16, Failure> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| Failure::assert("open", e.to_string()))
}

fn add(c: &Console, slot: usize, guest: u16) -> Value {
    match c.table.add(Redir { proto: Proto::Tcp, host_port: c.ports[slot], guest_port: guest }) {
        Ok(()) => json!("ok"),
        Err(AddError::Active) => json!("active"),
        Err(AddError::NoNat) => json!("no-nat"),
        Err(AddError::Bind(e)) => json!(format!("bind: {e}")),
    }
}

/// A NAT on `table`, activated as the virtio-net device's activation does: it starts the NAT's
/// thread, which takes the table's listeners at its first pass and holds them until the next.
fn new_nat(table: &Arc<Redirects>, attach: bool) -> Result<Nat, Failure> {
    let mut nat =
        Nat::new(Config { redirects: Some(table.clone()), ..Config::default() }).map_err(|e| Failure::assert("open", e.to_string()))?;
    if attach {
        nat.attach(RxReady::new(Arc::new(Doorbell::default())));
    }
    Ok(nat)
}

/// A guest reset: the old NAT goes (its thread joins), a new one attaches to the same table.
fn reset(c: &Console) -> Result<(), Failure> {
    let mut slot = c.nat.lock().unwrap_or_else(|e| e.into_inner());
    c.resetting.store(true, Ordering::SeqCst);
    drop(slot.take());
    let made = new_nat(&c.table, !c.planted);
    let nat = made.as_ref().ok().map(|_| ());
    *slot = made.ok();
    c.resetting.store(false, Ordering::SeqCst);
    nat.ok_or_else(|| Failure::assert("reset", "no NAT"))
}

pub struct ConsoleHost;

impl Host for ConsoleHost {
    type App = Console;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Console, Failure> {
        let table = Arc::new(Redirects::default());
        let nat = new_nat(&table, true)?;
        Ok(Console {
            table,
            nat: Mutex::new(Some(nat)),
            resetting: AtomicBool::new(false),
            ports: [free_port()?, free_port()?],
            planted: ctx.bug.as_deref() == Some(BUG),
        })
    }

    fn act(&self, c: &mut Console, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Add { slot, guest } => json!({ "add": add(c, slot, guest) }),
            Act::Del { slot } => json!({ "del": c.table.del(Proto::Tcp, c.ports[slot]) }),
            Act::Readd { slot, guest } => {
                let del = c.table.del(Proto::Tcp, c.ports[slot]);
                json!({ "del": del, "add": add(c, slot, guest) })
            }
            Act::Reset => {
                reset(c)?;
                json!({})
            }
            Act::ResetAdd { slot, guest } => {
                let c = &*c;
                let (res, (added, raced)) = std::thread::scope(|s| {
                    let resetter = s.spawn(|| reset(c));
                    // The add waits for the reset to be under way (or done: 200 ms), then races it.
                    let end = std::time::Instant::now() + std::time::Duration::from_millis(200);
                    while !c.resetting.load(Ordering::SeqCst) && std::time::Instant::now() < end {
                        std::hint::spin_loop();
                    }
                    let before = c.resetting.load(Ordering::SeqCst);
                    let mut added = add(c, slot, guest);
                    // Again for as long as the reset runs: a listed port answers `active`, so only the
                    // reset's gap between the old NAT and the new one can answer otherwise.
                    let mut raced = before;
                    while c.resetting.load(Ordering::SeqCst) {
                        if add(c, slot, guest) == json!("no-nat") {
                            added = json!("no-nat");
                            break;
                        }
                    }
                    raced &= added == json!("no-nat") || c.resetting.load(Ordering::SeqCst);
                    (resetter.join(), (added, raced))
                });
                res.map_err(|_| Failure::assert("reset", "the reset panicked"))??;
                json!({ "add": added, "raced": raced, "planted": c.planted })
            }
        })
    }

    fn observe(&self, c: &Console, _ctx: &HostCtx) -> Option<Value> {
        let listed: Vec<usize> = (0..2).filter(|&i| c.table.list().iter().any(|r| r.host_port == c.ports[i])).collect();
        Some(json!({ "listed": listed }))
    }
}

pub struct RedirTest;

fn listed(w: &World<'_, ()>, slot: usize) -> bool {
    w.snapshot("console").and_then(|v| v["listed"].as_array().cloned()).is_some_and(|l| l.contains(&json!(slot)))
}

impl Test for RedirTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "redir".into(),
            description: Some("the console's redir table against a running NAT".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["console".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("console", ConsoleHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for slot in 0..2 {
            c.push(Choice::exact(Act::Add { slot, guest: 5000 }));
            c.push(Choice::exact(Act::Del { slot }));
            c.push(Choice::exact(Act::Readd { slot, guest: 5001 }));
            c.push(Choice::exact(Act::ResetAdd { slot, guest: 5002 }));
        }
        c.push(Choice::exact(Act::Reset));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        // What the table listed before this step, for the reply to be judged against.
        let before = match &action {
            Act::Add { slot, .. } | Act::Del { slot } | Act::Readd { slot, .. } | Act::ResetAdd { slot, .. } => listed(w, *slot),
            Act::Reset => false,
        };
        w.emit("listed-before", before);
        w.send("console", action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, ()>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let before = w.events().iter().rev().find(|e| e.name == "listed-before").and_then(|e| e.data.as_bool()).unwrap_or(false);
        let action = sent.decode::<Act>().map_err(|e| Failure::assert("decode", e.to_string()))?;
        if let Some(del) = reply.get("del").and_then(Value::as_bool)
            && del != before
        {
            return Err(Failure::assert(
                "del-listed",
                format!("del answered {del} for a port the table {} list", if before { "did" } else { "didn't" }),
            ));
        }
        let add = reply.get("add").cloned();
        // The machine always has a NAT, or one is attaching.
        if add == Some(json!("no-nat")) {
            if reply["raced"] == json!(true) && reply["planted"] != json!(true) {
                // The window between the old NAT's drop and the new one's attach: #3421 (masked;
                // `--masks run` shows it).
                let mut f = Failure::known_bug("add-during-reset").with_issue("#3421");
                f.message = "an add answered NO_NAT while a guest reset was replacing the NAT".into();
                return Err(f);
            }
            return Err(Failure::assert(
                "no-nat-only-if-none",
                format!(
                    "an add answered NO_NAT though a NAT serves the table or is attaching (after {action:?}, raced with a reset: {})",
                    reply["raced"]
                ),
            ));
        }
        let expect_ok = match action {
            Act::Reset => return Ok(()),
            Act::Add { .. } | Act::ResetAdd { .. } => !before,
            Act::Readd { .. } => true,
            Act::Del { .. } => return Ok(()),
        };
        if expect_ok && add != Some(json!("ok")) {
            return Err(Failure::assert(
                "add-free-port",
                format!("add of a port the table no longer listed answered {add:?} ({action:?})"),
            ));
        }
        if !expect_ok && add != Some(json!("active")) {
            return Err(Failure::assert("add-free-port", format!("add of a listed port answered {add:?}, not active")));
        }
        Ok(())
    }
}
