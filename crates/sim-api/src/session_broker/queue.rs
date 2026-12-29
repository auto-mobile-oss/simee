//! `session_open {admission: "wait"}` (#5455): an open that can't have a device now keeps its place in
//! the farm's queue ([`sim_host::farm`], the one waiting boots take turns in) and looks again until one
//! is free or `timeout_s` passes. It holds no lease while it waits.
//!
//! Two things are waited for, and the ticket says which. An open that needs the host's room to boot
//! holds back every boot queued behind it, as a waiting boot does. One whose matches are all held
//! waits for those devices by name: the opens behind it leave them alone, and nothing else waits
//! for it, so an open that waits an hour for a busy phone doesn't stop the host's boots. When it
//! would also take a device made for it, its ticket says so, and the opens behind it that wait for
//! the same devices leave it the next one made ([`Ahead::another`], #5918). The ticket then says when
//! it last looked too, and a boot behind it that finds room lets it look once more first (#5922).

use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use sim_core::broker::admission::{Code, Mode};
use sim_core::broker::requirement::Requirement;
use sim_core::platform::Platform;
use sim_host::farm::{Entry, Farm, Queued, Ticket};

use super::{join_reasons, refuse};
use crate::params::str_param;

/// The method a session's ticket names.
const METHOD: &str = "session_open";
/// The pause between two looks.
#[cfg(not(test))]
pub(super) const LOOK_AGAIN: Duration = Duration::from_secs(2);
#[cfg(test)]
pub(super) const LOOK_AGAIN: Duration = Duration::from_millis(1);

/// Ends the subject of an open that has only the host's room to wait for to be made a device.
const OR_ANOTHER: &str = ", or a new one";

/// Why an open got no device this time.
pub(super) enum Halt {
    /// It never will: the refusal.
    Refused(String),
    /// It may later, once one of `devices` is free or, with a host code, the host has room. `another`: also once it has room to make one.
    Busy { code: Code, why: String, devices: Vec<String>, another: bool },
}

impl From<String> for Halt {
    fn from(refusal: String) -> Halt {
        Halt::Refused(refusal)
    }
}

/// What the callers queued ahead leave this one.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Ahead {
    /// An open ahead hasn't said yet which devices it waits for.
    pub choosing: bool,
    /// The devices opens ahead are to have.
    pub devices: Vec<String>,
    /// The held devices of the opens ahead that make another as soon as the host has room.
    pub another: Vec<String>,
    /// Why this one may not boot yet: one ahead boots, or waits for the host's room to.
    pub boots: Option<String>,
}

/// An open's place in the queue; none for an open that doesn't wait.
pub(super) struct Turn(Option<Ticket>);

impl Turn {
    /// Joins the queue when `p` asks to wait. The default is to refuse.
    pub fn join(state: &Path, p: &Value, req: &Requirement) -> Result<Turn, String> {
        match mode(p)? {
            Mode::Refuse => Ok(Turn(None)),
            Mode::Wait => {
                let entry = Entry {
                    pid: std::process::id(),
                    method: METHOD.into(),
                    subject: format!("a session on an {} device", if req.platform == Platform::Ios { "iOS" } else { "Android" }),
                    devices: Vec::new(),
                };
                let farm = Farm::at(state.join("farm"));
                let mut ticket = farm.join(entry).map_err(|e| format!("can't join the queue in {}: {e}", farm.dir().display()))?;
                let _ = ticket.wait_for_devices(Vec::new());
                Ok(Turn(Some(ticket)))
            }
        }
    }

    pub fn waits(&self) -> bool {
        self.0.is_some()
    }

    pub fn ahead(&self) -> Result<Ahead, Halt> {
        let Some(ticket) = &self.0 else { return Ok(Ahead::default()) };
        // Its place is unknown: it waits rather than go before the one ahead.
        ticket.ahead().map(|q| ahead_of(&q)).map_err(|e| Halt::Busy {
            code: Code::HostHold,
            why: format!("the queue can't be read: {e}"),
            devices: Vec::new(),
            another: false,
        })
    }

    /// Says what this open waits for now: `devices`, or with `code` a host one, room to boot one of them.
    /// `another`: or room to make one, which it last looked for from this moment on.
    pub fn waiting(&mut self, code: Code, devices: Vec<String>, another: Option<u64>) {
        if let Some(t) = &mut self.0 {
            let subject = t.entry().subject.trim_end_matches(OR_ANOTHER).to_owned();
            let _ = t.is_for(&if another.is_some() { subject + OR_ANOTHER } else { subject });
            // A ticket that can't be rewritten still holds its place.
            let _ = if code == Code::DeviceCap { t.wait_for_devices(devices) } else { t.wait_for_host(devices) };
            let _ = t.looked(another);
        }
    }

    /// Says this open has its device: the others it waited for are free to the ones behind. One to
    /// boot keeps the boots behind waiting until the open is over, as a boot does.
    pub fn took(&mut self, device: Option<&str>, boots: bool) {
        if let Some(t) = &mut self.0 {
            let devices = device.map(str::to_owned).into_iter().collect();
            let _ = if boots { t.wait_for_host(devices).and_then(|()| t.booting()) } else { t.wait_for_devices(devices) };
        }
    }
}

/// `admission`: `refuse` unless it says `wait`.
fn mode(p: &Value) -> Result<Mode, String> {
    match str_param(p, "admission") {
        None | Some("refuse") => Ok(Mode::Refuse),
        Some("wait") => Ok(Mode::Wait),
        Some(other) => Err(refuse(Code::InvalidRequirement, format!("admission is wait or refuse, not `{other}`"))),
    }
}

fn ahead_of(queue: &[Queued]) -> Ahead {
    let opens = || queue.iter().filter(|q| q.method == METHOD);
    let boots: Vec<&Queued> = queue.iter().filter(|q| !q.for_devices).collect();
    Ahead {
        choosing: opens().any(|q| q.for_devices && q.devices.is_empty()),
        devices: opens().flat_map(|q| q.devices.iter().cloned()).collect(),
        another: opens().filter(|q| q.for_devices && q.subject.ends_with(OR_ANOTHER)).flat_map(|q| q.devices.iter().cloned()).collect(),
        boots: boots.first().map(|first| {
            let of = if first.devices.is_empty() { String::new() } else { format!(" of {}", first.devices.join(", ")) };
            format!("queue: {} ahead of this one (first: pid {}'s {}{of}, {})", boots.len(), first.pid, first.method, first.state)
        }),
    }
}

/// The refusal of an open that waited all its time.
pub(super) fn timed_out(code: Code, why: &str, waited_s: u64) -> String {
    refuse(code, format!("no device was admitted within timeout_s {waited_s}{}", join_reasons(&[why.to_owned()])))
}
