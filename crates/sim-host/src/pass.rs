//! One pass over macOS's process table (#3987), for the devices' usage ([`crate::usage`]) and the
//! host's hogs ([`crate::hogs`]) together: the table (pid, parent, user, short name) from libproc,
//! the arguments of the few processes that name a device (read once per process, by pid and start
//! time), and one `proc_pid_rusage` per process.
//!
//! Without root that call refuses other users' processes. One that refused isn't asked again while
//! its row stays the same: a new name, parent or user can change the answer. Its CPU time comes from
//! its coalition instead, which the kernel tells any user: launchd starts each daemon in its own
//! ([`hogs::leaders`]).

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use sim_coresim::{coalition, procs};

use crate::hogs::{self, Member, Row, Table};
use crate::usage::{self, Attribution, Counters, Observation, Proc};

/// What stays true of a process from one pass to the next.
struct Known {
    row: procs::Proc,
    refused: bool,
    coalition: Option<u64>,
}

/// A process's start time, arguments, executable and iOS bundle id.
type Args = (u64, Vec<String>, String, Option<String>);

#[derive(Default)]
pub(crate) struct Reader {
    known: HashMap<i32, Known>,
    args: HashMap<i32, Args>,
}

/// The host's processes, read once.
pub(crate) struct Pass {
    at_ns: u64,
    procs: Vec<Proc>,
    used: HashMap<i32, procs::Usage>,
    /// CPU time of processes that refused, by the pid it is reported under.
    coalitions: HashMap<i32, u64>,
    owned: Attribution,
}

impl Reader {
    /// The table, with the usage of the devices' processes and simee's.
    pub(crate) fn devices(&mut self) -> Pass {
        let mut pass = self.read(false);
        for &pid in pass.owned.devices.iter().flat_map(|g| g.pids.iter()).chain(pass.owned.simee.iter()) {
            if !pass.used.contains_key(&pid)
                && let Some(u) = procs::usage(pid)
            {
                pass.used.insert(pid, u);
            }
        }
        pass
    }

    /// The table, with every process's usage.
    pub(crate) fn everything(&mut self) -> Pass {
        let mut pass = self.read(true);
        let member = |(&pid, k): (&i32, &Known)| {
            Some(Member { pid, ppid: k.row.ppid, coalition: k.coalition?, readable: !k.refused }).filter(|m| m.pid > 0)
        };
        for (id, pid) in hogs::leaders(self.known.iter().filter_map(member)) {
            if let Some(ns) = coalition::cpu_ns(id) {
                pass.coalitions.insert(pid, ns);
            }
        }
        pass
    }

    fn read(&mut self, every: bool) -> Pass {
        let at_ns = procs::now_ns();
        let table = procs::list();
        // A simulator's own children are read for the app label they were started under (#666).
        let simulators: HashSet<i32> = table.iter().filter(|r| r.name() == "launchd_sim").map(|r| r.pid).collect();
        let mut used = HashMap::with_capacity(if every { table.len() } else { 0 });
        let mut named = HashSet::new();
        let mut out = Vec::with_capacity(table.len());
        for row in &table {
            let name = row.name();
            let device_child = simulators.contains(&row.ppid);
            let names_device = usage::wants_argv(name) || device_child;
            let usage = if every {
                self.usage(row)
            } else if names_device {
                procs::usage(row.pid)
            } else {
                None
            };
            let mut proc = Proc { pid: row.pid, ppid: row.ppid, name: name.to_owned(), ..Proc::default() };
            if let Some(u) = usage {
                used.insert(row.pid, u);
                if names_device {
                    named.insert(row.pid);
                    (proc.argv, proc.exe, proc.app) = self.args(row, u.start_ns, device_child);
                }
            }
            out.push(proc);
        }
        self.args.retain(|pid, _| named.contains(pid));
        if every {
            let live: HashSet<i32> = table.iter().map(|r| r.pid).collect();
            self.known.retain(|pid, _| live.contains(pid));
        }
        let owned = usage::attribute(&out);
        Pass { at_ns, procs: out, used, coalitions: HashMap::new(), owned }
    }

    /// A process's usage, not asked for again once this user was refused it.
    fn usage(&mut self, row: &procs::Proc) -> Option<procs::Usage> {
        let known = self.known.get(&row.pid).filter(|k| k.row == *row);
        if known.is_some_and(|k| k.refused) {
            return None;
        }
        let used = procs::usage(row.pid);
        let refused = used.is_none();
        if known.is_none_or(|k| k.refused != refused) {
            self.known.insert(row.pid, Known { row: *row, refused, coalition: coalition::of(row.pid) });
        }
        used
    }

    fn args(&mut self, row: &procs::Proc, start_ns: u64, device_child: bool) -> (Vec<String>, String, Option<String>) {
        if let Some((_, argv, exe, app)) = self.args.get(&row.pid).filter(|a| a.0 == start_ns) {
            return (argv.clone(), exe.clone(), app.clone());
        }
        let b = procs::procargs(row.pid);
        // Only the processes that name a device keep their arguments.
        let own = b.as_deref().filter(|_| usage::wants_argv(row.name()));
        let argv = own.map(usage::argv_from_procargs).unwrap_or_default();
        let exe = own.map(usage::exe_from_procargs).unwrap_or_default();
        let app = b.as_deref().filter(|_| device_child).and_then(sim_core::app_usage::app_of_procargs);
        self.args.insert(row.pid, (start_ns, argv.clone(), exe.clone(), app.clone()));
        (argv, exe, app)
    }
}

impl Pass {
    pub(crate) fn observation(&self) -> Observation {
        let pids = self.owned.devices.iter().flat_map(|g| g.pids.iter()).chain(self.owned.simee.iter());
        let counters = pids.filter_map(|pid| Some((*pid, counters_of(self.used.get(pid)?)))).collect();
        Observation { at_ns: self.at_ns, attribution: self.owned.clone(), counters, host_ticks: sim_coresim::host::cpu_ticks() }
    }

    /// The host's own processes. The kernel (pid 0) is left out: its time is the thermal check's
    /// business.
    pub(crate) fn into_table(self) -> Option<Table> {
        let wall_s = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let Pass { at_ns, procs, used, coalitions, owned } = self;
        let row = |proc: Proc| {
            let u = used.get(&proc.pid);
            let cpu_ns = u.map(|u| u.cpu_ns).or_else(|| coalitions.get(&proc.pid).copied());
            Row { start: u.map_or(0, |u| u.start_ns), cpu_ns, proc }
        };
        let rows: Vec<Row> = procs.into_iter().filter(|p| p.pid > 0).map(row).collect();
        (!rows.is_empty()).then(|| Table::outside(at_ns, wall_s, rows, &owned))
    }
}

fn counters_of(u: &procs::Usage) -> Counters {
    Counters {
        start_ns: u.start_ns,
        cpu_ns: u.cpu_ns,
        child_cpu_ns: u.reaped_children_cpu_ns,
        resident_bytes: u.resident_bytes,
        footprint_bytes: u.footprint_bytes,
        disk_read_bytes: u.disk_read_bytes,
        disk_written_bytes: u.disk_written_bytes,
        energy_nj: u.energy_nj,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_refused_is_not_asked_again_until_its_row_changes() {
        let mut r = Reader::default();
        r.everything();
        let me = procs::proc(std::process::id() as i32).expect("this process");
        assert!(r.usage(&me).is_some());
        // Marked refused, though it would answer: only what the reader remembers can say no.
        r.known.get_mut(&me.pid).expect("known").refused = true;
        assert!(r.usage(&me).is_none(), "not asked");
        let mut other = me;
        other.uid += 1;
        assert!(r.usage(&other).is_some(), "asked under another user");
    }
}
