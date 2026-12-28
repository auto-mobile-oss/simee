//! For the devices' tests: does a device report what it writes to guest RAM ([`GuestRam::on_write`]), and before
//! the guest can see that it is done?
//!
//! RAM is compared with a copy from before the device ran, so a write that nobody thought of shows too.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;

pub struct Reports {
    mem: Arc<GuestRam>,
    seen: Arc<Mutex<Seen>>,
}

#[derive(Default)]
struct Seen {
    before: Vec<u8>,
    reports: Vec<(u64, u64)>,
    /// How often one of the words that say "done" was reported.
    done: usize,
    /// The RAM as the last of those reports found it.
    at_done: Vec<u8>,
    /// The first byte that had changed without a report when one of them was.
    missed: Option<u64>,
}

fn lock(seen: &Mutex<Seen>) -> MutexGuard<'_, Seen> {
    seen.lock().unwrap_or_else(PoisonError::into_inner)
}

fn copy(mem: &GuestRam) -> Vec<u8> {
    let mut all = vec![0; mem.len() as usize];
    mem.read(mem.base(), &mut all).expect("RAM without a hole");
    all
}

impl Seen {
    fn report(&mut self, mem: &GuestRam, done: &[u64], at: u64, len: u64) {
        self.reports.push((at, len));
        if done.iter().any(|d| (at..at + len).contains(d)) {
            self.done += 1;
            self.at_done = copy(mem);
            self.missed = self.missed.or_else(|| self.unreported(mem.base(), &self.at_done));
        }
    }

    /// The first byte of `now` that isn't as it was before, and that no report covers.
    fn unreported(&self, base: u64, now: &[u8]) -> Option<u64> {
        const PAGE: usize = 4096;
        let changed = now.chunks(PAGE).zip(self.before.chunks(PAGE)).enumerate().filter(|(_, (now, before))| now != before);
        let mut bytes = changed.flat_map(|(page, (now, before))| {
            (0..now.len()).filter(|&i| now[i] != before[i]).map(move |i| base + (page * PAGE + i) as u64)
        });
        bytes.find(|b| !self.reports.iter().any(|&(at, len)| (at..at + len).contains(b)))
    }

    /// The first of `written` where `now` has the 8 bytes there were before.
    fn unchanged(&self, base: u64, now: &[u8], written: &[u64]) -> Option<u64> {
        written.iter().copied().find(|at| {
            let i = (at - base) as usize;
            now[i..i + 8] == self.before[i..i + 8]
        })
    }
}

fn hex(at: Option<u64>) -> Option<String> {
    at.map(|at| format!("{at:#x}"))
}

impl Reports {
    /// Watches `mem` from here on. `done` are the words in it whose change tells the guest that a transfer has
    /// finished, such as a used ring's index. What the test itself writes counts as reported.
    pub fn watch(mem: &Arc<GuestRam>, done: &[u64]) -> Reports {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (to, ram, done) = (seen.clone(), Arc::downgrade(mem), done.to_vec());
        // Held until the copy is made: a report of a write that the copy lacks has to wait for it.
        let mut first = lock(&seen);
        mem.on_write(Box::new(move |at, len| {
            if let Some(ram) = ram.upgrade() {
                lock(&to).report(&ram, &done, at, len);
            }
        }))
        .expect("the RAM's first listener");
        first.before = copy(mem);
        drop(first);
        Reports { mem: mem.clone(), seen }
    }

    /// Waits until the device has said `n` times that it is done. Each time, every byte that had changed must have
    /// been reported, and by the last time there must have been something new at each of `written`.
    pub fn completed(&self, n: usize, written: &[u64]) {
        let start = Instant::now();
        while lock(&self.seen).done < n {
            assert!(start.elapsed() < Duration::from_secs(60), "{} of {n} completions", lock(&self.seen).done);
            std::thread::sleep(Duration::from_millis(1));
        }
        let seen = lock(&self.seen);
        assert_eq!(hex(seen.missed), None, "written, and not reported before the device said it was done");
        let late = seen.unchanged(self.mem.base(), &seen.at_done, written);
        assert_eq!(hex(late), None, "not written yet when the device said it was done");
    }

    /// For a device that is done when the call that made it work returns, and works on that thread: everything
    /// that changed was reported by now, and there is something new at each of `written`.
    pub fn wrote(&self, written: &[u64]) {
        let (seen, now) = (lock(&self.seen), copy(&self.mem));
        assert_eq!(hex(seen.unreported(self.mem.base(), &now)), None, "written and not reported");
        assert_eq!(hex(seen.unchanged(self.mem.base(), &now, written)), None, "not written");
    }
}

#[test]
fn a_write_that_is_reported_late_or_in_part_is_noticed() {
    const RAM: u64 = 0x4000_0000;
    const DONE: u64 = RAM + 0x100;
    let (data, index) = ((RAM + 0x4ffe, 8), (DONE, 2));
    for (reports, missed) in [
        (vec![data, index], None),
        (vec![index, data], Some(RAM + 0x4ffe)),
        (vec![(RAM + 0x4ffe, 7), index], Some(RAM + 0x5005)),
        (vec![(RAM + 0x4fff, 7), index], Some(RAM + 0x4ffe)),
    ] {
        let mem = GuestRam::new(RAM, 0x8000).expect("ram");
        let mut seen = Seen { before: copy(&mem), ..Seen::default() };
        mem.write(data.0, &[1; 8]).expect("data");
        mem.write_u16(DONE, 1).expect("index");
        reports.iter().for_each(|&(at, len)| seen.report(&mem, &[DONE], at, len));
        assert_eq!((seen.done, seen.missed), (1, missed), "{reports:x?}");
    }
}

#[test]
fn data_written_and_reported_after_the_completion_is_noticed() {
    const RAM: u64 = 0x4000_0000;
    const DONE: u64 = RAM + 0x100;
    for late in [false, true] {
        let mem = Arc::new(GuestRam::new(RAM, 0x8000).expect("ram"));
        let reports = Reports::watch(&mem, &[DONE]);
        let data = || mem.write(RAM + 0x4000, &[1; 8]).expect("data");
        if !late {
            data();
        }
        mem.write_u16(DONE, 1).expect("index");
        if late {
            data();
        }
        let seen = lock(&reports.seen);
        assert_eq!(seen.missed, None);
        assert_eq!(seen.unchanged(RAM, &seen.at_done, &[RAM + 0x4000]), late.then_some(RAM + 0x4000));
    }
}
