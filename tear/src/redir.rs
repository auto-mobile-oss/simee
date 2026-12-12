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
//! Invariants: `add-free-port`: an `add` of a port the table doesn't list, on a port nothing
//! else holds, is `OK` (stock's slirp closes a deleted redirection's socket at once);
//! `del-listed`: a `del` succeeds exactly when the table listed the port.

use std::net::{Ipv4Addr, TcpListener};
use std::sync::Arc;

use emu_vmm::net::redirect::{AddError, Redirects};
use emu_vmm::net::{Config, Nat};
use emu_vmm::virtio::Doorbell;
use emu_vmm::virtio::net::{Backend, RxReady};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::redir::{Proto, Redir};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Add { slot: usize, guest: u16 },
    Del { slot: usize },
    Readd { slot: usize, guest: u16 },
}

pub struct Console {
    table: Arc<Redirects>,
    _nat: Nat,
    ports: [u16; 2],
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

pub struct ConsoleHost;

impl Host for ConsoleHost {
    type App = Console;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, _ctx: &HostCtx) -> Result<Console, Failure> {
        let table = Arc::new(Redirects::default());
        let mut nat =
            Nat::new(Config { redirects: Some(table.clone()), ..Config::default() }).map_err(|e| Failure::assert("open", e.to_string()))?;
        // Activation, as the virtio-net device's: it starts the NAT's thread, which takes the
        // table's listeners at its first pass and holds them until the next.
        nat.attach(RxReady::new(Arc::new(Doorbell::default())));
        Ok(Console { table, _nat: nat, ports: [free_port()?, free_port()?] })
    }

    fn act(&self, c: &mut Console, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        Ok(match action {
            Act::Add { slot, guest } => json!({ "add": add(c, slot, guest) }),
            Act::Del { slot } => json!({ "del": c.table.del(Proto::Tcp, c.ports[slot]) }),
            Act::Readd { slot, guest } => {
                let del = c.table.del(Proto::Tcp, c.ports[slot]);
                json!({ "del": del, "add": add(c, slot, guest) })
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
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        // What the table listed before this step, for the reply to be judged against.
        let before = match &action {
            Act::Add { slot, .. } | Act::Del { slot } | Act::Readd { slot, .. } => listed(w, *slot),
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
        let expect_ok = match action {
            Act::Add { .. } => !before,
            Act::Readd { .. } => true,
            Act::Del { .. } => return Ok(()),
        };
        if expect_ok && add != Some(json!("ok")) {
            // A re-add right after a del finds the NAT still holding the deleted listener: #3333
            // (masked; `--masks run` shows it).
            if matches!(action, Act::Readd { .. }) && add.as_ref().and_then(Value::as_str).is_some_and(|a| a.starts_with("bind:")) {
                let mut f = Failure::known_bug("nat-holds-deleted-listener").with_issue("#3333");
                f.message = format!("del then add of one port answered {add:?}");
                return Err(f);
            }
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
