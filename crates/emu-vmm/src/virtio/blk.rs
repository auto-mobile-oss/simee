//! virtio-blk, served by one worker thread per disk so the vCPU that kicked the queue goes
//! straight back to the guest.
//!
//! A write the host's disk has no space for waits and is tried again until there is some (#5615),
//! while the worker serves everything else: an I/O error would have the guest's file system lose
//! the data, or turn read-only for good. QEMU's default (`werror=enospc`) stops the guest instead.
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;

use super::mmio::{F_RING_EVENT_IDX, F_RING_INDIRECT_DESC};
use super::queue::{Chain, Desc, Queue};
use super::{Activation, Doorbell, ID_BLOCK, Interrupt, VirtioDevice, queue_bit};
use crate::disk::Disk;

const F_SEG_MAX: u64 = 1 << 2;
const F_FLUSH: u64 = 1 << 9;
const F_DISCARD: u64 = 1 << 13;
const F_WRITE_ZEROES: u64 = 1 << 14;

const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;
const T_GET_ID: u32 = 8;
const T_DISCARD: u32 = 11;
const T_WRITE_ZEROES: u32 = 13;

const S_OK: u8 = 0;
const S_IOERR: u8 = 1;
const S_UNSUPP: u8 = 2;

use emu_diskmath::SECTOR;
const QUEUE_SIZE: u16 = 256;
const SEG_MAX: u32 = 126;

/// Largest single discard or write-zeroes segment (~2 GiB), as QEMU offers.
const MAX_DWZ_SECTORS: u32 = 0x3f_ffff;
/// Linux merges adjacent discards into one multi-segment request; write-zeroes is always one.
const MAX_DISCARD_SEG: u32 = 32;
const MAX_WRITE_ZEROES_SEG: u32 = 1;
/// Discard granularity: one host filesystem block (4 KiB on APFS), the unit holes are punched in.
const DISCARD_ALIGNMENT_SECTORS: u32 = 8;
/// `virtio_blk_discard_write_zeroes`: le64 sector, le32 num_sectors, le32 flags.
const DWZ_SEGMENT: usize = 16;
const DWZ_F_UNMAP: u32 = 1;

/// How long between two tries of the writes that wait for space.
const RETRY: Duration = Duration::from_millis(500);

/// How long a finished request's interrupt may wait for the next one to share it.
const HOLD: Duration = Duration::from_micros(50);
/// A request with this much data takes long enough that what finished before it is reported first.
const LONG_DATA: u64 = 64 << 10;

/// Why a request didn't go through.
enum Fail {
    /// The status the guest gets.
    Status(u8),
    /// The host's disk, or this user's quota on it, is full: the request waits.
    Full,
}

impl From<u8> for Fail {
    fn from(status: u8) -> Fail {
        Fail::Status(status)
    }
}

impl Fail {
    fn of(e: &io::Error) -> Fail {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Fail::Full,
            _ => Fail::Status(S_IOERR),
        }
    }
}

/// A disk whose writes wait for space on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wait {
    pub image: PathBuf,
    pub writes: usize,
    pub since: Instant,
}

/// The disks of one device whose writes wait, by serial (the console's `disk status`).
#[derive(Debug, Default)]
pub struct Waits(Mutex<BTreeMap<String, Wait>>);

impl Waits {
    pub fn list(&self) -> Vec<(String, Wait)> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// `writes` of the disk `serial` wait now. Says so when that starts and when it ends.
    fn set(&self, serial: &str, image: &Path, writes: usize) {
        let mut all = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if writes == 0 {
            if let Some(was) = all.remove(serial) {
                eprintln!("emu: disk {serial}: there is space again; the writes that waited {} s are done", was.since.elapsed().as_secs());
            }
        } else if let Some(wait) = all.get_mut(serial) {
            wait.writes = writes;
        } else {
            eprintln!("emu: disk {serial}: no space left for {}: the guest's writes wait until there is", image.display());
            all.insert(serial.to_owned(), Wait { image: image.to_path_buf(), writes, since: Instant::now() });
        }
    }

    /// The device stops: the `failed` writes that still wait won't be made.
    fn give_up(&self, serial: &str, failed: usize) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(serial);
        eprintln!("emu: disk {serial}: stopped with no space left: {failed} waiting guest writes failed");
    }
}

pub struct Blk {
    disk: Arc<Mutex<Disk>>,
    capacity_sectors: u64,
    serial: String,
    bell: Arc<Doorbell>,
    worker: Option<JoinHandle<()>>,
    image: PathBuf,
    waits: Arc<Waits>,
}

impl Blk {
    pub fn new(disk: Disk, serial: impl Into<String>) -> Blk {
        let capacity_sectors = disk.size() / SECTOR;
        Blk {
            disk: Arc::new(Mutex::new(disk)),
            capacity_sectors,
            serial: serial.into(),
            bell: Arc::default(),
            worker: None,
            image: PathBuf::new(),
            waits: Arc::default(),
        }
    }

    /// Reports writes that wait for space to `waits`, as those of the file `image`.
    pub fn report(mut self, image: &Path, waits: Arc<Waits>) -> Blk {
        (self.image, self.waits) = (image.to_path_buf(), waits);
        self
    }

    fn worker(&self, mem: Arc<GuestRam>, irq: Arc<Interrupt>, queue: Queue) -> Worker {
        Worker {
            mem,
            irq,
            queue,
            disk: self.disk.clone(),
            capacity_sectors: self.capacity_sectors,
            serial: self.serial.clone(),
            chain: Chain::default(),
            segs: Vec::new(),
            waiting: Vec::new(),
            next_try: Instant::now(),
            image: self.image.clone(),
            waits: self.waits.clone(),
            owed: None,
            hold: HOLD,
        }
    }

    fn stop_worker(&mut self) {
        if let Some(handle) = self.worker.take() {
            self.bell.stop();
            let _ = handle.join();
            self.bell.restart();
        }
    }
}

impl Drop for Blk {
    /// The machine is stopping (a signal, the console's `kill`, a power-off or a reset): the
    /// worker finishes the request it is serving, then the disk syncs once, so what the guest
    /// wrote is on the drive when emu exits (#388).
    fn drop(&mut self) {
        self.stop_worker();
        let mut disk = self.disk.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = disk.sync() {
            eprintln!("emu: syncing disk {} at stop: {e}", self.serial);
        }
    }
}

impl VirtioDevice for Blk {
    fn device_id(&self) -> u32 {
        ID_BLOCK
    }

    fn features(&self) -> u64 {
        F_SEG_MAX | F_FLUSH | F_DISCARD | F_WRITE_ZEROES | F_RING_INDIRECT_DESC | F_RING_EVENT_IDX
    }

    fn num_queues(&self) -> usize {
        1
    }

    fn queue_max_size(&self) -> u16 {
        QUEUE_SIZE
    }

    fn read_config(&self, offset: u64, data: &mut [u8]) {
        let mut cfg = [0u8; 0x40];
        cfg[0x00..0x08].copy_from_slice(&self.capacity_sectors.to_le_bytes());
        cfg[0x0c..0x10].copy_from_slice(&SEG_MAX.to_le_bytes());
        cfg[0x24..0x28].copy_from_slice(&MAX_DWZ_SECTORS.to_le_bytes()); // max_discard_sectors
        cfg[0x28..0x2c].copy_from_slice(&MAX_DISCARD_SEG.to_le_bytes());
        cfg[0x2c..0x30].copy_from_slice(&DISCARD_ALIGNMENT_SECTORS.to_le_bytes());
        cfg[0x30..0x34].copy_from_slice(&MAX_DWZ_SECTORS.to_le_bytes()); // max_write_zeroes_sectors
        cfg[0x34..0x38].copy_from_slice(&MAX_WRITE_ZEROES_SEG.to_le_bytes());
        cfg[0x38] = 1; // write_zeroes_may_unmap: zeroed ranges become holes either way
        // Logical blocks stay 512 bytes (no VIRTIO_BLK_F_BLK_SIZE): the images' GPTs are laid
        // out in 512-byte LBAs.
        let off = offset as usize;
        for (i, b) in data.iter_mut().enumerate() {
            *b = cfg.get(off + i).copied().unwrap_or(0);
        }
    }

    fn activate(&mut self, act: Activation) -> Result<(), String> {
        let cfg = act.queues.first().copied().flatten().ok_or("block request queue not enabled")?;
        self.stop_worker();
        let queue = Queue::new(cfg, act.features & F_RING_EVENT_IDX != 0);
        let mut w = self.worker(act.mem, act.irq, queue);
        let b = self.bell.clone();
        let handle = std::thread::Builder::new()
            .name(format!("blk-{}", self.serial))
            .spawn(move || {
                crate::device_thread();
                w.run(&b);
            })
            .map_err(|e| e.to_string())?;
        self.worker = Some(handle);
        Ok(())
    }

    fn notify(&mut self, _queue: u16) {
        if self.worker.is_some() {
            self.bell.ring();
        }
    }

    fn doorbell(&self, _queue: u16) -> Option<Arc<Doorbell>> {
        Some(self.bell.clone())
    }

    fn reset(&mut self) {
        self.stop_worker();
    }
}

struct Worker {
    mem: Arc<GuestRam>,
    irq: Arc<Interrupt>,
    queue: Queue,
    disk: Arc<Mutex<Disk>>,
    capacity_sectors: u64,
    serial: String,
    /// Reused for every request: the popped chain and its data buffers as `(gpa, len)`.
    chain: Chain,
    segs: Vec<(u64, usize)>,
    /// Requests that wait for space, oldest first, and when they are tried again.
    waiting: Vec<Chain>,
    next_try: Instant,
    image: PathBuf,
    waits: Arc<Waits>,
    /// Since when a finished request's interrupt is owed, and how long it may be.
    owed: Option<Instant>,
    hold: Duration,
}

impl Worker {
    /// Serves the queue until the device stops.
    fn run(&mut self, bell: &Doorbell) {
        loop {
            let rung = if self.waiting.is_empty() {
                bell.wait().then_some(true)
            } else {
                bell.wait_timeout(self.next_try.saturating_duration_since(Instant::now()))
            };
            match rung {
                None => return self.give_up(),
                Some(true) => self.drain(),
                Some(false) => {}
            }
            if !self.waiting.is_empty() && Instant::now() >= self.next_try {
                self.retry();
            }
        }
    }

    /// Tries what waits for space again.
    fn retry(&mut self) {
        for chain in std::mem::take(&mut self.waiting) {
            match self.handle(&chain) {
                Some(written) => {
                    self.used(chain.head, written);
                }
                None => self.waiting.push(chain),
            }
        }
        self.waits.set(&self.serial, &self.image, self.waiting.len());
        self.next_try = Instant::now() + RETRY;
        self.interrupt();
    }

    /// The device stops: what still waits fails.
    fn give_up(&mut self) {
        let waiting = std::mem::take(&mut self.waiting);
        if waiting.is_empty() {
            return;
        }
        self.waits.give_up(&self.serial, waiting.len());
        for chain in &waiting {
            let written = chain.descs.last().map_or(0, |status| u32::from(self.mem.write(status.addr, &[S_IOERR]).is_ok()));
            self.used(chain.head, written);
        }
        self.interrupt();
    }

    /// Hands a served request back; false when the ring can't be written.
    fn used(&mut self, head: u16, written: u32) -> bool {
        let ok = self.queue.add_used(&self.mem, head, written).map_err(|e| eprintln!("emu: blk-{}: {e}", self.serial)).is_ok();
        if ok && self.owed.is_none() {
            self.owed = Some(Instant::now());
        }
        ok
    }

    /// The interrupt for what finished since the last one, if the driver wants it.
    fn interrupt(&mut self) {
        if self.owed.take().is_some() && self.queue.should_notify(&self.mem) {
            self.irq.raise_queues(queue_bit(0));
        }
    }

    /// Before a request is served: what finished earlier doesn't wait for a long one, nor for longer
    /// than `hold` behind short ones (#3934).
    fn interrupt_before(&mut self, long: bool) {
        if self.owed.is_some_and(|since| long || since.elapsed() >= self.hold) {
            self.interrupt();
        }
    }

    /// Serves every published request. Kicks are off while it runs (the guest publishing more
    /// meanwhile costs it no MMIO exit); turning them back on rechecks the ring, so a request
    /// published just before that is served here rather than waiting for a kick that never comes.
    fn drain(&mut self) {
        let mut chain = std::mem::take(&mut self.chain);
        'session: loop {
            self.queue.disable_notify(&self.mem);
            loop {
                match self.queue.pop_into(&self.mem, &mut chain) {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(e) => {
                        eprintln!("emu: blk-{}: {e}", self.serial);
                        // Kicks back on, or the guest has no way left to wake the worker.
                        self.queue.enable_notify(&self.mem);
                        break 'session;
                    }
                }
                let Some(written) = self.handle(&chain) else {
                    if self.waiting.is_empty() {
                        self.next_try = Instant::now() + RETRY;
                    }
                    self.waiting.push(std::mem::take(&mut chain));
                    self.waits.set(&self.serial, &self.image, self.waiting.len());
                    continue;
                };
                if !self.used(chain.head, written) {
                    self.queue.enable_notify(&self.mem);
                    break 'session;
                }
            }
            if !self.queue.enable_notify(&self.mem) {
                break;
            }
        }
        self.chain = chain;
        self.interrupt();
    }

    /// Executes one request; returns the number of bytes written into guest buffers, or `None`
    /// when the host's disk is full: the request isn't answered then and is to be tried again.
    fn handle(&mut self, chain: &Chain) -> Option<u32> {
        let descs = &chain.descs;
        let Some(status) = descs.last().filter(|d| d.write && d.len >= 1) else {
            return Some(0);
        };
        let header = match descs.first().filter(|d| !d.write && d.len >= 16) {
            Some(h) => h,
            None => return Some(0),
        };
        let mut hdr = [0u8; 16];
        if self.mem.read(header.addr, &mut hdr).is_err() {
            return Some(0);
        }
        let typ = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let sector = u64::from_le_bytes(hdr[8..16].try_into().unwrap_or_default());
        let data = &descs[1..descs.len() - 1];
        let long = match typ {
            T_IN | T_OUT => data.iter().map(|d| u64::from(d.len)).sum::<u64>() >= LONG_DATA,
            _ => typ != T_GET_ID,
        };
        self.interrupt_before(long);
        let mut written = 0u32;
        let result: Result<(), Fail> = (|| match typ {
            // The data buffers go to the disk as one vectored request (one preadv/pwritev).
            T_IN | T_OUT => {
                let off = emu_diskmath::sector_offset(sector).ok_or(S_IOERR)?;
                let want_write = typ == T_IN;
                self.segs.clear();
                for d in data {
                    if d.write != want_write {
                        return Err(S_IOERR.into());
                    }
                    self.segs.push((d.addr, d.len as usize));
                }
                if typ == T_IN {
                    let disk = self.disk.lock().map_err(|_| S_IOERR)?;
                    disk.read_vectored_to_guest(&self.mem, off, &self.segs).map_err(|_| S_IOERR)?;
                    written = data.iter().fold(0u32, |n, d| n.saturating_add(d.len));
                } else {
                    let mut disk = self.disk.lock().map_err(|_| S_IOERR)?;
                    disk.write_vectored_from_guest(&self.mem, off, &self.segs).map_err(|e| Fail::of(&e))?;
                }
                Ok(())
            }
            // A full disk here isn't waited for: the host has dropped what it couldn't write, so
            // another try would answer "done" for lost data.
            T_FLUSH => Ok(self.disk.lock().map_err(|_| S_IOERR)?.flush().map_err(|_| S_IOERR)?),
            T_GET_ID => {
                let mut id = [0u8; 20];
                let s = self.serial.as_bytes();
                id[..s.len().min(20)].copy_from_slice(&s[..s.len().min(20)]);
                let d = data.first().filter(|d| d.write).ok_or(S_IOERR)?;
                let n = (d.len as usize).min(20);
                self.mem.write(d.addr, &id[..n]).map_err(|_| S_IOERR)?;
                written += n as u32;
                Ok(())
            }
            T_DISCARD | T_WRITE_ZEROES => self.discard_write_zeroes(typ, data),
            _ => Err(S_UNSUPP.into()),
        })();
        let code = match result {
            Ok(()) => S_OK,
            Err(Fail::Status(c)) => c,
            Err(Fail::Full) => return None,
        };
        if self.mem.write(status.addr, &[code]).is_ok() {
            written += 1;
        }
        Some(written)
    }

    /// DISCARD and WRITE_ZEROES: both make the ranges read back as zeroes and free their host
    /// storage (a discarded range may read back as anything, so zeroes are fine). The whole
    /// request is validated before any segment is applied.
    fn discard_write_zeroes(&self, typ: u32, data: &[Desc]) -> Result<(), Fail> {
        let (max_seg, allowed_flags) = if typ == T_DISCARD { (MAX_DISCARD_SEG, 0) } else { (MAX_WRITE_ZEROES_SEG, DWZ_F_UNMAP) };
        if data.iter().any(|d| d.write) {
            return Err(S_IOERR.into());
        }
        let total: usize = data.iter().map(|d| d.len as usize).sum();
        if total == 0 || !total.is_multiple_of(DWZ_SEGMENT) {
            return Err(S_IOERR.into());
        }
        if total / DWZ_SEGMENT > max_seg as usize {
            return Err(S_UNSUPP.into());
        }
        let mut payload = vec![0u8; total];
        let mut at = 0;
        for d in data {
            self.mem.read(d.addr, &mut payload[at..at + d.len as usize]).map_err(|_| S_IOERR)?;
            at += d.len as usize;
        }
        let mut ranges = Vec::with_capacity(total / DWZ_SEGMENT);
        for seg in payload.as_chunks::<DWZ_SEGMENT>().0 {
            let sector = u64::from_le_bytes(seg[0..8].try_into().map_err(|_| S_IOERR)?);
            let num = u32::from_le_bytes(seg[8..12].try_into().map_err(|_| S_IOERR)?);
            let flags = u32::from_le_bytes(seg[12..16].try_into().map_err(|_| S_IOERR)?);
            // Inside the disk's whole sectors, or refused (proved in verify/).
            let range = emu_diskmath::dwz_segment(sector, num, flags, allowed_flags, MAX_DWZ_SECTORS, self.capacity_sectors).map_err(
                |e| match e {
                    emu_diskmath::SegError::IoErr => S_IOERR,
                    emu_diskmath::SegError::Unsupp => S_UNSUPP,
                },
            )?;
            ranges.push(range);
        }
        let mut disk = self.disk.lock().map_err(|_| S_IOERR)?;
        for (offset, len) in ranges {
            disk.zero_range(offset, len).map_err(|e| Fail::of(&e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::irq::TestLine;
    use crate::ram_reports::Reports;
    use crate::virtio::InterruptMessage;
    use crate::virtio::queue::tests::{Driver, RAM_BASE};

    fn request(mem: &GuestRam, drv: &mut Driver, typ: u32, sector: u64, data: (u64, u32, bool)) -> u16 {
        let hdr = RAM_BASE + 0x20000;
        let mut h = [0u8; 16];
        h[..4].copy_from_slice(&typ.to_le_bytes());
        h[8..].copy_from_slice(&sector.to_le_bytes());
        mem.write(hdr, &h).expect("hdr");
        drv.push(mem, &[(hdr, 16, false), data, (RAM_BASE + 0x21000, 1, true)])
    }

    fn worker(blk: &Blk, mem: &Arc<GuestRam>, irq: &Arc<Interrupt>, drv: &Driver) -> Worker {
        blk.worker(mem.clone(), irq.clone(), Queue::new(drv.cfg, false))
    }

    fn status(mem: &GuestRam) -> u8 {
        let mut st = [0u8; 1];
        mem.read(RAM_BASE + 0x21000, &mut st).expect("status");
        st[0]
    }

    /// Writes `virtio_blk_discard_write_zeroes` segments at `addr`; returns the payload length.
    fn segments(mem: &GuestRam, addr: u64, segs: &[(u64, u32, u32)]) -> u32 {
        for (i, &(sector, num, flags)) in segs.iter().enumerate() {
            let mut s = [0u8; 16];
            s[..8].copy_from_slice(&sector.to_le_bytes());
            s[8..12].copy_from_slice(&num.to_le_bytes());
            s[12..].copy_from_slice(&flags.to_le_bytes());
            mem.write(addr + 16 * i as u64, &s).expect("segment");
        }
        16 * segs.len() as u32
    }

    /// Device-side cost of reads, as the guest issues them during boot: batches of requests at
    /// spread sectors, each popped, served by `pread` into guest RAM, and completed.
    ///     cargo test --release -p simee-emu-vmm blk_read_throughput -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn blk_read_throughput() {
        use std::time::Instant;
        const FILE: u64 = 64 << 20;
        let path = std::env::temp_dir().join(format!("emu-blk-bench-{}.img", std::process::id()));
        let data: Vec<u8> = (0..FILE).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        std::fs::write(&path, &data).expect("image");
        for (kind, disk) in [("persistent", Disk::persistent(&path)), ("ephemeral", Disk::ephemeral(&path))] {
            let disk = disk.expect("disk");
            let blk = Blk::new(disk, "bench");
            let mem = Arc::new(GuestRam::new(RAM_BASE, 64 << 20).expect("ram"));
            let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
            for (size, total) in [(4096u32, 64u64 << 20), (65536, 512 << 20)] {
                let mut drv = Driver::new(256);
                let mut w = worker(&blk, &mem, &irq, &drv);
                let batch = 64u64;
                let start = Instant::now();
                let mut done = 0u64;
                let mut n = 0u64;
                while done < total {
                    for i in 0..batch {
                        let hdr = RAM_BASE + 0x10_0000 + i * 32;
                        let sector = (n * 7919 % (FILE / u64::from(size))) * u64::from(size) / 512;
                        let mut h = [0u8; 16];
                        h[..4].copy_from_slice(&T_IN.to_le_bytes());
                        h[8..].copy_from_slice(&sector.to_le_bytes());
                        mem.write(hdr, &h).expect("hdr");
                        let buf = RAM_BASE + 0x20_0000 + i * u64::from(size);
                        drv.push(&mem, &[(hdr, 16, false), (buf, size, true), (hdr + 16, 1, true)]);
                        n += 1;
                    }
                    w.drain();
                    done += batch * u64::from(size);
                }
                let secs = start.elapsed().as_secs_f64();
                println!(
                    "blk {kind:<10} {:>3} KiB reads: {:>7.0} req/s, {:>6.0} MiB/s, {:>5.1} us/req",
                    size / 1024,
                    n as f64 / secs,
                    (done >> 20) as f64 / secs,
                    secs * 1e6 / n as f64
                );
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Linux-shaped requests: one indirect table of a header, 32 scattered 4 KiB pages (every
    /// other page, so no two are guest-adjacent) and a status byte, i.e. one 128 KiB request.
    /// Reads and writes, persistent and ephemeral.
    ///     cargo test --release -p simee-emu-vmm blk_scattered_throughput -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn blk_scattered_throughput() {
        use std::time::Instant;
        const FILE: u64 = 64 << 20;
        const SEGS: u64 = 32;
        const REQ: u64 = SEGS * 4096;
        let path = std::env::temp_dir().join(format!("emu-blk-sg-bench-{}.img", std::process::id()));
        let data: Vec<u8> = (0..FILE).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        std::fs::write(&path, &data).expect("image");
        for (kind, disk) in [("persistent", Disk::persistent(&path)), ("ephemeral", Disk::ephemeral(&path))] {
            let blk = Blk::new(disk.expect("disk"), "bench");
            let mem = Arc::new(GuestRam::new(RAM_BASE, 64 << 20).expect("ram"));
            let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
            // Reads of a clean disk, writes, then reads again (an ephemeral overlay now covers it).
            for (op, typ) in [("read", T_IN), ("write", T_OUT), ("reread", T_IN)] {
                let mut drv = Driver::new(256);
                let mut w = worker(&blk, &mem, &irq, &drv);
                let (batch, total) = (32u64, 512u64 << 20);
                let start = Instant::now();
                let (mut done, mut n) = (0u64, 0u64);
                while done < total {
                    for i in 0..batch {
                        let hdr = RAM_BASE + 0x10_0000 + i * 32;
                        let sector = (n * 7919 % (FILE / REQ)) * REQ / 512;
                        let mut h = [0u8; 16];
                        h[..4].copy_from_slice(&typ.to_le_bytes());
                        h[8..].copy_from_slice(&sector.to_le_bytes());
                        mem.write(hdr, &h).expect("hdr");
                        let bufs: Vec<(u64, u32, bool)> = std::iter::once((hdr, 16, false))
                            .chain((0..SEGS).map(|s| (RAM_BASE + 0x40_0000 + (i * SEGS + s) * 0x2000, 4096, typ == T_IN)))
                            .chain(std::iter::once((hdr + 16, 1, true)))
                            .collect();
                        drv.push_indirect(&mem, RAM_BASE + 0x20_0000 + i * 0x400, &bufs);
                        n += 1;
                    }
                    w.drain();
                    done += batch * REQ;
                }
                let secs = start.elapsed().as_secs_f64();
                let mut st = [0u8; 1];
                mem.read(RAM_BASE + 0x10_0010, &mut st).expect("status");
                assert_eq!(st[0], S_OK, "{kind} {op}");
                println!(
                    "blk {kind:<10} {op:<6} 32x4KiB: {:>6.0} req/s, {:>6.0} MiB/s, {:>6.1} us/req",
                    n as f64 / secs,
                    (done >> 20) as f64 / secs,
                    secs * 1e6 / n as f64
                );
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Runs `reqs` reads of `segs` scattered 4 KiB pages each, with a driver thread publishing
    /// (up to `depth` in flight) while the worker thread drains, the way a guest and the blk
    /// worker race. The driver kicks whenever Linux's `virtqueue_kick_prepare` would. Returns
    /// (seconds, kicks). Panics if the driver waits 10 s without a completion: a lost wakeup.
    fn race(event_idx: bool, reqs: u32, depth: u16, segs: u64) -> (f64, u32) {
        use std::time::{Duration, Instant};
        let path = std::env::temp_dir().join(format!("emu-blk-race-{}-{event_idx}-{reqs}-{depth}-{segs}.img", std::process::id()));
        std::fs::write(&path, vec![5u8; 1 << 20]).expect("image");
        let blk = Blk::new(Disk::persistent(&path).expect("disk"), "race");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 64 << 20).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(256);
        let mut w = worker(&blk, &mem, &irq, &drv);
        w.queue = Queue::new(drv.cfg, event_idx);
        let bell = Arc::new(Doorbell::default());
        let b = bell.clone();
        let handle = std::thread::spawn(move || {
            while b.wait() {
                w.drain();
            }
        });
        let (mut kicks, mut sent) = (0u32, 0u32);
        let (mut last_used, mut last_progress) = (0u16, Instant::now());
        let start = Instant::now();
        loop {
            let used = drv.used_idx(&mem);
            if used != last_used {
                (last_used, last_progress) = (used, Instant::now());
            }
            if u32::from(used) == reqs & 0xffff && sent == reqs {
                break;
            }
            assert!(last_progress.elapsed() < Duration::from_secs(10), "lost wakeup: {sent} sent, used.idx {used}, {kicks} kicks");
            if sent < reqs && drv.avail_idx().wrapping_sub(used) < depth {
                let slot = u64::from(sent % u32::from(depth));
                let hdr = RAM_BASE + 0x10_0000 + slot * 32;
                let mut h = [0u8; 16];
                h[8..].copy_from_slice(&(u64::from(sent) * segs * 8 % (2048 - segs * 8)).to_le_bytes());
                mem.write(hdr, &h).expect("hdr");
                let bufs: Vec<(u64, u32, bool)> = std::iter::once((hdr, 16, false))
                    .chain((0..segs).map(|s| (RAM_BASE + 0x40_0000 + (slot * segs + s) * 0x2000, 4096, true)))
                    .chain(std::iter::once((hdr + 16, 1, true)))
                    .collect();
                let old = drv.avail_idx();
                drv.push_indirect(&mem, RAM_BASE + 0x20_0000 + slot * 0x400, &bufs);
                sent += 1;
                if drv.needs_kick(&mem, old, event_idx) {
                    kicks += 1;
                    bell.ring();
                }
            } else {
                std::hint::spin_loop();
            }
        }
        let secs = start.elapsed().as_secs_f64();
        bell.stop();
        handle.join().expect("worker");
        let _ = std::fs::remove_file(&path);
        (secs, kicks)
    }

    /// The driver and the worker race on avail.idx and the notification state: every request
    /// completes (no lost wakeup), with and without event-idx.
    #[test]
    fn racing_driver_never_loses_a_wakeup() {
        for event_idx in [true, false] {
            for depth in [1, 4, 64] {
                race(event_idx, 3000, depth, 1);
                race(event_idx, 300, depth, 8);
            }
        }
    }

    /// Counts raises, each on its own: a line only moves once the driver has acknowledged the last.
    #[derive(Default)]
    struct Raises(AtomicU32);

    impl InterruptMessage for Raises {
        fn signal(&self, _bits: u32, _queues: u64) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// What finished is reported before a long request starts, and before the next short one once
    /// it has waited `hold`; short requests otherwise share one interrupt, and each interrupt
    /// asks the driver again (#3934).
    #[test]
    fn a_finished_request_does_not_wait_for_the_queue_to_drain() {
        let path = std::env::temp_dir().join(format!("emu-blk-early-{}.img", std::process::id()));
        std::fs::write(&path, vec![0u8; 1 << 20]).expect("image");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let small = (RAM_BASE + 0x30000, 512, true);
        let big = (RAM_BASE + 0x40000, LONG_DATA as u32, true);
        let never = Duration::MAX;
        for (what, hold, wanted, reqs, raised) in [
            ("short ones share", never, true, [(T_IN, small); 3], 1),
            ("after the hold", Duration::ZERO, true, [(T_IN, small); 3], 3),
            ("before a flush", never, true, [(T_IN, small), (T_IN, small), (T_FLUSH, small)], 2),
            ("before a big read", never, true, [(T_IN, small), (T_IN, big), (T_IN, small)], 2),
            ("suppressed", Duration::ZERO, false, [(T_IN, small); 3], 0),
        ] {
            let raises = Arc::new(Raises::default());
            let irq = Arc::new(Interrupt::message(raises.clone()));
            let mut drv = Driver::new(64);
            let blk = Blk::new(Disk::persistent(&path).expect("disk"), "early");
            let mut w = worker(&blk, &mem, &irq, &drv);
            w.hold = hold;
            mem.write_u16(drv.cfg.avail, u16::from(!wanted)).expect("flags");
            for (i, (typ, data)) in (0..).zip(reqs) {
                let hdr = RAM_BASE + 0x20000 + i * 32;
                mem.write(hdr, &[0; 16]).expect("hdr");
                mem.write(hdr, &typ.to_le_bytes()).expect("type");
                drv.push(&mem, &[(hdr, 16, false), data, (hdr + 16, 1, true)]);
            }
            w.drain();
            assert_eq!(drv.used_idx(&mem), 3, "{what}: all served");
            assert_eq!(raises.0.load(Ordering::SeqCst), raised, "{what}");
            assert!(w.owed.is_none(), "{what}: nothing owed");
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Kicks (MMIO exits on a real guest) per request while the worker drains.
    ///     cargo test --release -p simee-emu-vmm blk_kicks_while_draining -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn blk_kicks_while_draining() {
        const N: u32 = 50_000;
        for (event_idx, segs) in [(true, 1u64), (true, 32), (false, 32)] {
            for depth in [1u16, 2, 4, 16, 64] {
                let (secs, kicks) = race(event_idx, N, depth, segs);
                println!(
                    "blk race event_idx={event_idx:<5} {segs:>2}x4KiB depth {depth:>2}: {:>7.0} req/s, {:.3} kicks/req",
                    f64::from(N) / secs,
                    f64::from(kicks) / f64::from(N)
                );
            }
        }
    }

    #[test]
    fn discard_and_write_zeroes() {
        const SECTORS: u64 = 128;
        let path = std::env::temp_dir().join(format!("emu-blk-dwz-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; (SECTORS * SECTOR) as usize]).expect("write");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(64);
        let blk = Blk::new(Disk::persistent(&path).expect("open"), "vdc");
        assert_eq!(blk.features() & (F_DISCARD | F_WRITE_ZEROES), F_DISCARD | F_WRITE_ZEROES);
        let mut cfg = [0u8; 0x18];
        blk.read_config(0x24, &mut cfg);
        assert_eq!(&cfg[0..4], &MAX_DWZ_SECTORS.to_le_bytes(), "max_discard_sectors");
        assert_eq!(&cfg[8..12], &8u32.to_le_bytes(), "discard_sector_alignment");
        assert_eq!(cfg[0x14], 1, "write_zeroes_may_unmap");
        let mut w = worker(&blk, &mem, &irq, &drv);
        let seg = RAM_BASE + 0x30000;
        let mut send = |w: &mut Worker, typ: u32, segs: &[(u64, u32, u32)]| {
            let len = segments(&mem, seg, segs);
            request(&mem, &mut drv, typ, 0, (seg, len, false));
            w.drain();
            status(&mem)
        };

        // Unaligned write-zeroes (punch path writes the zeroes), an aligned discard (a real
        // hole), a two-segment discard and a write-zeroes that allows unmapping.
        assert_eq!(send(&mut w, T_WRITE_ZEROES, &[(1, 2, 0)]), S_OK);
        assert_eq!(send(&mut w, T_DISCARD, &[(16, 64, 0)]), S_OK);
        assert_eq!(send(&mut w, T_DISCARD, &[(100, 4, 0), (110, 2, 0)]), S_OK);
        assert_eq!(send(&mut w, T_WRITE_ZEROES, &[(120, 8, DWZ_F_UNMAP)]), S_OK);
        let data = std::fs::read(&path).expect("read");
        let zeroed =
            |s: u64| (1..3).contains(&s) || (16..80).contains(&s) || (100..104).contains(&s) || (110..112).contains(&s) || s >= 120;
        for s in 0..SECTORS {
            let want = if zeroed(s) { 0 } else { 7 };
            let bytes = &data[(s * SECTOR) as usize..((s + 1) * SECTOR) as usize];
            assert!(bytes.iter().all(|&b| b == want), "sector {s}");
        }

        // Rejections leave the disk alone.
        assert_eq!(send(&mut w, T_DISCARD, &[(0, 1, DWZ_F_UNMAP)]), S_UNSUPP, "unmap flag on discard");
        assert_eq!(send(&mut w, T_WRITE_ZEROES, &[(0, 1, 2)]), S_UNSUPP, "unknown flag");
        assert_eq!(send(&mut w, T_WRITE_ZEROES, &[(0, 1, 0), (4, 1, 0)]), S_UNSUPP, "too many segments");
        assert_eq!(send(&mut w, T_DISCARD, &[(0, 1, 0), (SECTORS - 1, 2, 0)]), S_IOERR, "past the end");
        assert_eq!(send(&mut w, T_WRITE_ZEROES, &[(u64::MAX, 2, 0)]), S_IOERR, "overflow");
        request(&mem, &mut drv, T_DISCARD, 0, (seg, 8, false)); // truncated segment
        w.drain();
        assert_eq!(status(&mem), S_IOERR);
        assert_eq!(std::fs::read(&path).expect("read")[0], 7, "first sector untouched");
        let _ = std::fs::remove_file(path);
    }

    /// A Linux-shaped request (indirect table, scattered pages) is served as one vectored
    /// request: data lands in each page in order, and a buffer of the wrong direction fails it.
    #[test]
    fn scattered_requests_read_and_write_every_segment() {
        let path = std::env::temp_dir().join(format!("emu-blk-sg-{}", std::process::id()));
        let image: Vec<u8> = (0..64 * 1024u32).map(|i| (i * 31 % 251) as u8).collect();
        std::fs::write(&path, &image).expect("write");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(16);
        let blk = Blk::new(Disk::persistent(&path).expect("open"), "vdd");
        let mut w = worker(&blk, &mem, &irq, &drv);
        let (hdr, st) = (RAM_BASE + 0x20000, RAM_BASE + 0x21000);
        let pages = [(RAM_BASE + 0x40000, 4096u32), (RAM_BASE + 0x42000, 512), (RAM_BASE + 0x42200, 1024), (RAM_BASE + 0x48000, 2560)];
        let send = |w: &mut Worker, drv: &mut Driver, typ: u32, sector: u64, write: bool| {
            let mut h = [0u8; 16];
            h[..4].copy_from_slice(&typ.to_le_bytes());
            h[8..].copy_from_slice(&sector.to_le_bytes());
            mem.write(hdr, &h).expect("hdr");
            let bufs: Vec<(u64, u32, bool)> = std::iter::once((hdr, 16, false))
                .chain(pages.iter().map(|&(a, l)| (a, l, write)))
                .chain(std::iter::once((st, 1, true)))
                .collect();
            let i = drv.avail_idx();
            drv.push_indirect(&mem, RAM_BASE + 0x6000 + u64::from(i) * 0x100, &bufs);
            w.drain();
            (status(&mem), drv.used(&mem, i).1)
        };
        // Read 8 KiB from sector 3.
        assert_eq!(send(&mut w, &mut drv, T_IN, 3, true), (S_OK, 8192 + 1));
        let mut at = 3 * 512;
        for &(a, l) in &pages {
            let mut got = vec![0u8; l as usize];
            mem.read(a, &mut got).expect("r");
            assert_eq!(got, image[at..at + l as usize], "page {a:#x}");
            at += l as usize;
        }
        // Write them back at sector 40, then check the file.
        assert_eq!(send(&mut w, &mut drv, T_OUT, 40, false), (S_OK, 1));
        let file = std::fs::read(&path).expect("read");
        assert_eq!(file[40 * 512..40 * 512 + 8192], image[3 * 512..3 * 512 + 8192]);
        // A device-writable buffer in a write request fails it before anything is written.
        assert_eq!(send(&mut w, &mut drv, T_OUT, 0, true).0, S_IOERR);
        assert_eq!(std::fs::read(&path).expect("read")[..512], image[..512]);
        let _ = std::fs::remove_file(path);
    }

    /// Reads that take every way to guest RAM a disk has: the file, and an ephemeral disk's changes and
    /// zeroed ranges; and what goes there without a disk read.
    #[test]
    fn what_a_request_wrote_is_reported_before_its_used_entry() {
        let path = std::env::temp_dir().join(format!("emu-blk-reports-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; 0x8000]).expect("write");
        let (hdr, status) = (RAM_BASE + 0x20000, RAM_BASE + 0x21000);
        let (a, b) = (RAM_BASE + 0x30000, RAM_BASE + 0x40800);
        let changed = || {
            let mut disk = Disk::ephemeral(&path).expect("open");
            disk.preload(0x1000, &[5; 0x1000]).expect("preload");
            disk.zero_range(0x3000, 0x1000).expect("zero");
            disk
        };
        let reads = [(a, 0x2800, true), (b, 0x3800, true)];
        for (name, disk, typ, sector, bufs, written) in [
            ("file", Disk::persistent(&path).expect("open"), T_IN, 0, &reads[..], &[a, b, status][..]),
            ("unchanged base", Disk::ephemeral(&path).expect("open"), T_IN, 0, &reads[..], &[a, b, status][..]),
            ("changes", changed(), T_IN, 0, &reads[..], &[a, a + 0x1000, b, b + 0x800, b + 0x1800, status][..]),
            ("past the end", changed(), T_IN, 0x40, &reads[..], &[status][..]),
            ("id", changed(), T_GET_ID, 0, &reads[..1], &[a, status][..]),
        ] {
            println!("{name}");
            let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
            mem.write(RAM_BASE, &vec![0xee; 0x10_0000]).expect("fill");
            let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
            let mut drv = Driver::new(16);
            mem.write(RAM_BASE, &vec![0; 0x8000]).expect("rings");
            mem.write(hdr, &[&u64::from(typ).to_le_bytes()[..], &u64::to_le_bytes(sector)].concat()).expect("hdr");
            drv.push(&mem, &[&[(hdr, 16, false)][..], bufs, &[(status, 1, true)]].concat());
            let mut w = worker(&Blk::new(disk, "vda"), &mem, &irq, &drv);
            let reports = Reports::watch(&mem, &[drv.used_idx_at()]);
            w.drain();
            reports.completed(1, written);
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_stopping_device_syncs_its_disk_once_its_worker_has_stopped() {
        let path = std::env::temp_dir().join(format!("emu-blk-stop-{}", std::process::id()));
        std::fs::write(&path, vec![0u8; 8192]).expect("write");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(16);
        let mut blk = Blk::new(Disk::persistent(&path).expect("open"), "vdb");
        blk.activate(Activation { mem: mem.clone(), irq, queues: vec![Some(drv.cfg)], features: 0 }).expect("activate");
        let buf = RAM_BASE + 0x30000;
        mem.write(buf, &[5u8; 512]).expect("w");
        mem.write(RAM_BASE + 0x21000, &[0xff]).expect("status");
        request(&mem, &mut drv, T_OUT, 3, (buf, 512, false));
        blk.notify(0);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while status(&mem) != S_OK {
            assert!(std::time::Instant::now() < until, "the worker never served the request");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let disk = blk.disk.clone();
        drop(blk);
        assert_eq!(disk.lock().expect("disk").syncs(), 1, "the stop synced the disk once");
        assert_eq!(std::fs::read(&path).expect("read")[3 * 512..4 * 512], [5u8; 512]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reads_writes_and_reports_status() {
        let path = std::env::temp_dir().join(format!("emu-blk-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; 8192]).expect("write");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let line = Arc::new(TestLine::default());
        let irq = Arc::new(Interrupt::new(line.clone()));
        let mut drv = Driver::new(16);
        let blk = Blk::new(Disk::persistent(&path).expect("open"), "vda");
        let mut w = worker(&blk, &mem, &irq, &drv);
        let buf = RAM_BASE + 0x30000;
        mem.write(buf, &[9u8; 512]).expect("w");
        request(&mem, &mut drv, T_OUT, 2, (buf, 512, false));
        w.drain();
        assert_eq!(mem.read_u16(RAM_BASE + 0x21000).expect("status") & 0xff, u16::from(S_OK));
        assert!(line.level());
        request(&mem, &mut drv, T_IN, 1, (buf, 1024, true));
        w.drain();
        let mut got = vec![0u8; 1024];
        mem.read(buf, &mut got).expect("r");
        assert!(got[..512].iter().all(|&b| b == 7) && got[512..].iter().all(|&b| b == 9));
        assert_eq!(drv.used(&mem, 1).1, 1025);
        request(&mem, &mut drv, T_IN, 16, (buf, 512, true)); // past the end
        w.drain();
        assert_eq!(status(&mem), S_IOERR);
        request(&mem, &mut drv, 99, 0, (buf, 512, true));
        w.drain();
        assert_eq!(status(&mem), S_UNSUPP);
        let _ = std::fs::remove_file(path);
    }

    /// A 1 KiB write of `fill` at `sector` as its own request `n` (each has its own header, data
    /// and status), and the status it has.
    fn write_as(mem: &GuestRam, drv: &mut Driver, n: u64, sector: u64, fill: u8) {
        let at = RAM_BASE + 0x40000 + n * 0x1000;
        let mut h = [0u8; 16];
        h[..4].copy_from_slice(&T_OUT.to_le_bytes());
        h[8..].copy_from_slice(&sector.to_le_bytes());
        mem.write(at, &h).expect("hdr");
        mem.write(at + 0x100, &[fill; 1024]).expect("data");
        mem.write(at + 0x800, &[0xff]).expect("status");
        drv.push(mem, &[(at, 16, false), (at + 0x100, 1024, false), (at + 0x800, 1, true)]);
    }

    fn status_of(mem: &GuestRam, n: u64) -> u8 {
        let mut st = [0u8; 1];
        mem.read(RAM_BASE + 0x40000 + n * 0x1000 + 0x800, &mut st).expect("status");
        st[0]
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_write_waits_for_space_while_reads_and_flushes_go_on() {
        let path = std::env::temp_dir().join(format!("emu-blk-full-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; 8192]).expect("write");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(64);
        let waits = Arc::new(Waits::default());
        let mut blk = Blk::new(Disk::persistent(&path).expect("open"), "userdata").report(&path, waits.clone());
        blk.activate(Activation { mem: mem.clone(), irq, queues: vec![Some(drv.cfg)], features: 0 }).expect("activate");

        blk.disk.lock().expect("disk").fill(Some(io::ErrorKind::StorageFull));
        write_as(&mem, &mut drv, 0, 2, 9);
        write_as(&mem, &mut drv, 1, 4, 8);
        blk.notify(0);
        until("both writes wait", || waits.list().first().is_some_and(|(_, w)| w.writes == 2));
        let (disk, wait) = waits.list().remove(0);
        assert_eq!((disk.as_str(), wait.image.as_path()), ("userdata", path.as_path()));

        // A read and a flush are answered, and the writes still wait after tries of their own.
        let buf = RAM_BASE + 0x30000;
        for (typ, data) in [(T_IN, (buf, 512, true)), (T_FLUSH, (buf, 0, true))] {
            mem.write(RAM_BASE + 0x21000, &[0xff]).expect("status");
            request(&mem, &mut drv, typ, 2, data);
            blk.notify(0);
            until("answered beside the waiting writes", || status(&mem) == S_OK);
        }
        std::thread::sleep(RETRY * 2);
        assert_eq!((status_of(&mem, 0), status_of(&mem, 1)), (0xff, 0xff), "unanswered");
        assert_eq!(waits.list()[0].1.since, wait.since, "one wait, not one per try");

        blk.disk.lock().expect("disk").fill(None);
        until("the writes go through", || status_of(&mem, 0) == S_OK && status_of(&mem, 1) == S_OK);
        until("nothing waits", || waits.list().is_empty());
        let data = std::fs::read(&path).expect("read");
        assert_eq!((&data[1024..2048], &data[2048..3072]), (&[9u8; 1024][..], &[8u8; 1024][..]));

        // Over a quota is the same; a stop ends the wait and the write fails.
        blk.disk.lock().expect("disk").fill(Some(io::ErrorKind::QuotaExceeded));
        write_as(&mem, &mut drv, 2, 6, 5);
        blk.notify(0);
        until("the third write waits", || !waits.list().is_empty());
        drop(blk);
        assert_eq!((status_of(&mem, 2), waits.list()), (S_IOERR, Vec::new()));
        assert_eq!(std::fs::read(&path).expect("read")[3072], 7, "not written");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn any_other_write_error_goes_to_the_guest_at_once() {
        let path = std::env::temp_dir().join(format!("emu-blk-gone-{}", std::process::id()));
        std::fs::write(&path, vec![7u8; 8192]).expect("write");
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(16);
        let blk = Blk::new(Disk::persistent(&path).expect("open"), "vda");
        let mut w = worker(&blk, &mem, &irq, &drv);
        blk.disk.lock().expect("disk").fill(Some(io::ErrorKind::NotConnected));
        write_as(&mem, &mut drv, 0, 2, 9);
        w.drain();
        assert_eq!((status_of(&mem, 0), w.waiting.len()), (S_IOERR, 0));
        let _ = std::fs::remove_file(path);
    }

    /// `SIMEE_TEST_FULL_DISK`: a directory on a small file system of its own, which this fills.
    #[cfg(unix)]
    #[test]
    #[ignore = "fills the file system it is given: scripts/check-volumes.sh"]
    fn a_really_full_disk() {
        use std::fs::File;
        use std::io::Write as _;
        let dir = PathBuf::from(std::env::var_os("SIMEE_TEST_FULL_DISK").expect("SIMEE_TEST_FULL_DISK"));
        let (path, ballast) = (dir.join("full.img"), dir.join("ballast"));
        File::create(&path).and_then(|f| f.set_len(8 << 20)).expect("image");
        let free = |p: &Path| rustix::fs::statvfs(p).map(|s| s.f_bavail * s.f_frsize).expect("statvfs");
        assert!(free(&dir) < 1 << 30, "not a small file system: {}", dir.display());
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut drv = Driver::new(64);
        let waits = Arc::new(Waits::default());
        let mut blk = Blk::new(Disk::persistent(&path).expect("open"), "userdata").report(&path, waits.clone());
        blk.activate(Activation { mem: mem.clone(), irq, queues: vec![Some(drv.cfg)], features: 0 }).expect("activate");

        let mut fill = File::create(&ballast).expect("ballast");
        for piece in [1 << 20, 4096, 512] {
            let block = vec![0xa5u8; piece];
            while fill.write_all(&block).is_ok() {}
        }
        let _ = fill.sync_all();
        // Far apart, so each needs blocks of its own.
        for n in 0..16 {
            write_as(&mem, &mut drv, n, 1024 * n, 0x40 + n as u8);
        }
        blk.notify(0);
        until("a write waits", || !waits.list().is_empty());
        std::thread::sleep(RETRY * 3);
        assert!(!waits.list().is_empty(), "still full");

        drop(fill);
        std::fs::remove_file(&ballast).expect("space again");
        until("every write goes through", || (0..16).all(|n| status_of(&mem, n) == S_OK));
        drop(blk);
        let data = std::fs::read(&path).expect("read");
        for n in 0..16_usize {
            assert!(data[n * 1024 * 512..][..1024].iter().all(|&b| b == 0x40 + n as u8), "write {n}");
        }
        std::fs::remove_file(path).expect("clean");
    }
}
