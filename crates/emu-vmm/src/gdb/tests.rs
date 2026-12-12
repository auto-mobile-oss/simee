//! The protocol end to end: a gdb client over an in-memory connection, `gdbstub` serving a
//! [`Stub`] over the [`Fake`] backend. Nothing here needs a hypervisor.
#![allow(clippy::unwrap_used)]

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use gdbstub::conn::{Connection, ConnectionExt};
use gdbstub_arch::aarch64::reg::AArch64CoreRegs;

use super::fake::{B_SELF, Fake, brk};
use super::stub::{DebugError, Debuggee, Event, Run, serve};
use super::swbp::GuestMem;
use crate::profile::mmu::Translation;

/// The backend the server thread owns and the test inspects.
#[derive(Clone)]
struct Shared(Arc<Mutex<Fake>>);

impl GuestMem for Shared {
    fn read_phys(&self, ipa: u64, buf: &mut [u8]) -> bool {
        self.0.lock().unwrap().read_phys(ipa, buf)
    }
    fn write_phys(&mut self, ipa: u64, data: &[u8]) -> bool {
        self.0.lock().unwrap().write_phys(ipa, data)
    }
}

impl Debuggee for Shared {
    fn vcpus(&self) -> usize {
        self.0.lock().unwrap().vcpus()
    }
    fn read_regs(&mut self, v: usize) -> Result<AArch64CoreRegs, DebugError> {
        self.0.lock().unwrap().read_regs(v)
    }
    fn write_regs(&mut self, v: usize, r: &AArch64CoreRegs) -> Result<(), DebugError> {
        self.0.lock().unwrap().write_regs(v, r)
    }
    fn translation(&mut self, v: usize) -> Result<Translation, DebugError> {
        self.0.lock().unwrap().translation(v)
    }
    fn run(&mut self, plan: &[Run], i: &mut dyn FnMut() -> bool) -> Result<Event, DebugError> {
        self.0.lock().unwrap().run(plan, i)
    }
    fn reinject(&mut self, v: usize, e: u64, f: u64) -> Result<(), DebugError> {
        self.0.lock().unwrap().reinject(v, e, f)
    }
    fn trap_debug_exceptions(&mut self, on: bool) -> Result<(), DebugError> {
        self.0.lock().unwrap().trap_debug_exceptions(on)
    }
}

struct Chan {
    rx: Receiver<u8>,
    tx: Sender<u8>,
    peeked: Option<u8>,
}

impl Connection for Chan {
    type Error = io::Error;
    fn write(&mut self, byte: u8) -> io::Result<()> {
        self.tx.send(byte).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ConnectionExt for Chan {
    fn read(&mut self) -> io::Result<u8> {
        if let Some(b) = self.peeked.take() {
            return Ok(b);
        }
        self.rx.recv().map_err(|_| io::ErrorKind::UnexpectedEof.into())
    }
    fn peek(&mut self) -> io::Result<Option<u8>> {
        if self.peeked.is_none() {
            match self.rx.try_recv() {
                Ok(b) => self.peeked = Some(b),
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
                Err(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
            }
        }
        Ok(self.peeked)
    }
}

struct Session {
    fake: Arc<Mutex<Fake>>,
    tx: Option<Sender<u8>>,
    rx: Receiver<u8>,
    server: Option<JoinHandle<()>>,
}

fn checksum(body: &[u8]) -> u8 {
    body.iter().fold(0u8, |a, b| a.wrapping_add(*b))
}

impl Session {
    fn start(fake: Fake) -> Session {
        let fake = Arc::new(Mutex::new(fake));
        let (ctx, srx) = channel();
        let (stx, crx) = channel();
        let dbg = Shared(fake.clone());
        let conn = Chan { rx: srx, tx: stx, peeked: None };
        let server = std::thread::spawn(move || {
            let _ = serve(Box::new(dbg), Box::new(conn));
        });
        Session { fake, tx: Some(ctx), rx: crx, server: Some(server) }
    }

    fn byte(&self) -> u8 {
        self.rx.recv_timeout(Duration::from_secs(10)).expect("the stub answers")
    }

    fn raw(&self, b: u8) {
        // The server may have hung up (after a detach).
        let _ = self.tx.as_ref().unwrap().send(b);
    }

    /// Sends `body` as a packet and returns the reply's body.
    fn send(&self, body: &str) -> String {
        self.send_only(body);
        self.reply()
    }

    fn send_only(&self, body: &str) {
        self.raw(b'$');
        body.bytes().for_each(|b| self.raw(b));
        self.raw(b'#');
        format!("{:02x}", checksum(body.as_bytes())).bytes().for_each(|b| self.raw(b));
    }

    /// Reads the next packet (acking the ack of ours first, if it is the next byte).
    fn reply(&self) -> String {
        loop {
            match self.byte() {
                b'$' => break,
                b'+' => {}
                other => panic!("unexpected byte {other:#x}"),
            }
        }
        let mut body = Vec::new();
        loop {
            match self.byte() {
                b'#' => break,
                b => body.push(b),
            }
        }
        let sum = [self.byte(), self.byte()];
        assert_eq!(std::str::from_utf8(&sum).unwrap(), format!("{:02x}", checksum(&body)));
        self.raw(b'+');
        String::from_utf8(body).unwrap()
    }

    /// `g`'s reply with its run-length encoding expanded.
    fn regs(&self) -> String {
        let packed = self.send("g");
        let mut out = String::new();
        let mut it = packed.chars();
        while let Some(c) = it.next() {
            if c == '*' {
                let n = it.next().unwrap() as usize - 29;
                let last = out.chars().last().unwrap();
                out.extend(std::iter::repeat_n(last, n));
            } else {
                out.push(c);
            }
        }
        out
    }

    fn pc(&self, vcpu: usize) -> u64 {
        self.fake.lock().unwrap().regs[vcpu].pc
    }

    fn finish(mut self) -> Arc<Mutex<Fake>> {
        self.tx = None;
        self.server.take().unwrap().join().unwrap();
        self.fake.clone()
    }
}

/// vCPU 0 (gdb thread 1) is selected for register and memory packets.
fn attached(fake: Fake) -> Session {
    let s = Session::start(fake);
    assert_eq!(s.send("Hg1"), "OK");
    s
}

fn word_at(s: &Session, addr: usize) -> String {
    s.send(&format!("m{addr:x},4"))
}

#[test]
fn the_threads_are_the_vcpus() {
    let s = Session::start(Fake::new(3, 16));
    assert_eq!(s.send("qfThreadInfo"), "m01,02,03");
    assert_eq!(s.send("qsThreadInfo"), "l");
    s.finish();
}

#[test]
fn registers_round_trip_through_a_vcpu() {
    let mut fake = Fake::new(2, 16);
    fake.regs[1].x[3] = 0x1122_3344_5566_7788;
    fake.regs[1].pc = 0x20;
    let s = Session::start(fake);
    assert_eq!(s.send("Hg2"), "OK");
    let g = s.regs();
    // x0..x30, sp, pc: 8 bytes each, little-endian hex.
    assert_eq!(&g[3 * 16..4 * 16], "8877665544332211");
    assert_eq!(&g[32 * 16..33 * 16], "2000000000000000");
    // Write x5 and read it back; the other vCPU is untouched.
    let mut g = s.regs();
    g.replace_range(5 * 16..6 * 16, "efbeadde00000000");
    assert_eq!(s.send(&format!("G{g}")), "OK");
    assert_eq!(&s.regs()[5 * 16..6 * 16], "efbeadde00000000");
    assert_eq!(s.send("Hg1"), "OK");
    assert_eq!(&s.regs()[5 * 16..6 * 16], "0000000000000000");
    let fake = s.finish();
    assert_eq!(fake.lock().unwrap().regs[1].x[5], 0xdead_beef);
}

#[test]
fn memory_reads_and_writes_cross_a_page() {
    let mut fake = Fake::new(1, 2048);
    fake.ram[0xff8..0x1008].copy_from_slice(&(0u8..16).collect::<Vec<_>>());
    let s = attached(fake);
    assert_eq!(s.send("mff8,10"), "000102030405060708090a0b0c0d0e0f");
    assert_eq!(s.send("Mffc,8:aabbccddeeff0011"), "OK");
    assert_eq!(s.send("mff8,10"), "00010203aabbccddeeff00110c0d0e0f");
    s.finish();
}

#[test]
fn memory_outside_ram_is_efault() {
    let s = attached(Fake::new(1, 16));
    assert_eq!(s.send("m100000,4"), "E0e");
    assert_eq!(s.send("M100000,1:00"), "E0e");
    // A read is translated and moved a page at a time: one that runs off RAM fails whole.
    assert_eq!(s.send("m3c,4"), "1f2003d5");
    assert_eq!(s.send("m3c,8"), "E0e");
    s.finish();
}

#[test]
fn a_breakpoint_stops_the_guest_and_memory_shows_the_original_word() {
    let s = attached(Fake::new(1, 64));
    assert_eq!(s.send("Z0,8,4"), "OK");
    assert!(s.send("vCont;c").starts_with("T05"));
    assert_eq!(s.pc(0), 8);
    // Stopped: the `brk` is out of guest memory.
    assert_eq!(word_at(&s, 8), "1f2003d5");
    assert!(s.fake.lock().unwrap().trapping);
    s.finish();
}

#[test]
fn continuing_from_a_breakpoint_steps_off_it_then_reaches_the_next() {
    let s = attached(Fake::new(1, 64));
    assert_eq!(s.send("Z0,8,4"), "OK");
    assert_eq!(s.send("Z0,18,4"), "OK");
    assert!(s.send("vCont;c").starts_with("T05"));
    assert_eq!(s.pc(0), 8);
    assert!(s.send("vCont;c").starts_with("T05"));
    assert_eq!(s.pc(0), 0x18);
    // The step off the first breakpoint ran alone: one Step, then a Continue.
    let ran = s.fake.lock().unwrap().ran.clone();
    assert_eq!(ran, vec![vec![Run::Continue], vec![Run::Step], vec![Run::Continue]]);
    s.finish();
}

#[test]
fn a_removed_breakpoint_no_longer_stops() {
    let mut fake = Fake::new(1, 64);
    fake.put(0x40, B_SELF);
    fake.interrupt_after = 64;
    let s = attached(fake);
    assert_eq!(s.send("Z0,8,4"), "OK");
    assert_eq!(s.send("z0,8,4"), "OK");
    assert_eq!(s.send("z0,8,4"), "E16");
    s.send_only("vCont;c");
    s.raw(3);
    assert_eq!(s.reply(), "S02");
    assert_eq!(s.pc(0), 0x40);
    s.finish();
}

#[test]
fn a_guest_brk_that_is_not_ours_goes_back_to_the_guest() {
    let mut fake = Fake::new(1, 64);
    fake.put(0x10, brk(0x800));
    let s = attached(fake);
    assert_eq!(s.send("Z0,20,4"), "OK");
    assert!(s.send("vCont;c").starts_with("T05"));
    assert_eq!(s.pc(0), 0x20);
    let fake = s.fake.lock().unwrap();
    assert_eq!(fake.reinjected, vec![(0, super::esr::brk_esr(0x800))]);
    drop(fake);
    s.finish();
}

#[test]
fn step_releases_only_the_named_vcpu() {
    // gdb locks the scheduler for a lone step: the vCPU it didn't name stays held.
    let s = Session::start(Fake::new(2, 16));
    // gdbstub reports a finished step without a thread: gdb takes it for the one it stepped.
    assert_eq!(s.send("vCont;s:2"), "S05");
    assert_eq!(s.pc(1), 4);
    assert_eq!(s.pc(0), 0);
    assert_eq!(s.fake.lock().unwrap().ran, vec![vec![Run::Hold, Run::Step]]);
    s.finish();
}

#[test]
fn ctrl_c_stops_a_running_guest() {
    let mut fake = Fake::new(1, 16);
    fake.put(0, B_SELF);
    let s = attached(fake);
    s.send_only("vCont;c");
    s.raw(3);
    assert_eq!(s.reply(), "S02");
    // Stopped and still answering.
    assert_eq!(&s.regs()[32 * 16..33 * 16], "0000000000000000");
    s.finish();
}

#[test]
fn dropping_the_connection_leaves_no_breakpoint_in_memory() {
    let mut fake = Fake::new(1, 64);
    fake.put(0, B_SELF);
    let s = attached(fake);
    assert_eq!(s.send("Z0,0,4"), "OK");
    // `b .` at 0 is the breakpoint's address: the guest takes it while planted.
    assert!(s.send("vCont;c").starts_with("T05"));
    assert!(s.fake.lock().unwrap().trapping);
    let fake = s.finish();
    assert_eq!(fake.lock().unwrap().ram[0..4], B_SELF.to_le_bytes());
    // Detached: the guest's own BRKs no longer exit to the VMM.
    assert!(!fake.lock().unwrap().trapping);
}

#[test]
fn detach_turns_trapping_off() {
    let s = attached(Fake::new(1, 64));
    assert_eq!(s.send("Z0,8,4"), "OK");
    assert!(s.send("vCont;c").starts_with("T05"));
    assert!(s.fake.lock().unwrap().trapping);
    assert_eq!(s.send("D"), "OK");
    let fake = s.finish();
    assert!(!fake.lock().unwrap().trapping);
}
