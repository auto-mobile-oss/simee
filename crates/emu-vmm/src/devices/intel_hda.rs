//! Intel HDA (ICH6, `8086:2668`), the sound card stock gives API 29, 30 and 31 images
//! (`-soundhw hda`; none enables `VirtioSndCard`), with QEMU's duplex codec
//! ([`super::hda_codec`]) at address 0. Stock's layout and evidence: docs/reference/stock-board.md
//! "Intel HDA".
//!
//! Modeled: the global registers and controller reset (the codec answers in STATESTS), the CORB
//! and RIRB rings the driver sends verbs and reads responses through, the immediate command
//! registers, four input and four output stream descriptors with their buffer descriptor lists,
//! the DMA position buffer, the 24 MHz wall clock, and the interrupt status, raised as a level on
//! INTA. Stock signals through MSI (its GICv2m); this board has no MSI controller on arm64, so the
//! guest driver falls back to INTx, which stock's interrupt-map routes to SPI 4.
//!
//! A stream moves one buffer descriptor's worth of audio when that entry's time at the stream's
//! rate has passed, on the host's clock: playback reads the entry from guest memory and sends it
//! to the host output and the capture tap, capture writes the injected audio or silence. The
//! link position (LPIB) and the position buffer therefore sit on period boundaries whenever the
//! driver looks, as its interrupt check (`azx_position_ok`) wants, and nothing wakes while no
//! stream runs. As with virtio-snd, the guest's clock is the stream's nominal rate, never the
//! host device's.
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;

use super::hda_codec::{Codec, StreamFormat};
use crate::audio::host::{Command, Direction, Host};
use crate::audio::inject::Inject;
use crate::audio::tap::{PcmFormat, Tap};
use crate::audio::{self, Format, Options, Reader, Ring};
use crate::bus::MmioDevice;
use crate::irq::IrqLine;

pub const VENDOR: u16 = 0x8086;
pub const DEVICE: u16 = 0x2668;
/// Multimedia, audio device (HD Audio).
pub const CLASS: u32 = 0x04_03_00;
/// What stock's function reports as its subsystem.
pub const SUBSYSTEM: (u16, u16) = (0x1af4, 0x1100);
/// BAR0's size: the register block.
pub const BAR_SIZE: u64 = 0x4000;

// Global registers.
const GCAP: usize = 0x00;
const VMIN: usize = 0x02;
const VMAJ: usize = 0x03;
const OUTPAY: usize = 0x04;
const INPAY: usize = 0x06;
const GCTL: usize = 0x08;
const WAKEEN: usize = 0x0c;
const STATESTS: usize = 0x0e;
const GSTS: usize = 0x10;
const INTCTL: usize = 0x20;
const INTSTS: usize = 0x24;
const WALCLK: usize = 0x30;
const OLD_SSYNC: usize = 0x34;
const SSYNC: usize = 0x38;
const CORBLBASE: usize = 0x40;
const CORBUBASE: usize = 0x44;
const CORBWP: usize = 0x48;
const CORBRP: usize = 0x4a;
const CORBCTL: usize = 0x4c;
const CORBSTS: usize = 0x4d;
const CORBSIZE: usize = 0x4e;
const RIRBLBASE: usize = 0x50;
const RIRBUBASE: usize = 0x54;
const RIRBWP: usize = 0x58;
const RINTCNT: usize = 0x5a;
const RIRBCTL: usize = 0x5c;
const RIRBSTS: usize = 0x5d;
const RIRBSIZE: usize = 0x5e;
const ICOI: usize = 0x60;
const IRII: usize = 0x64;
const ICS: usize = 0x68;
const DPLBASE: usize = 0x70;
const DPUBASE: usize = 0x74;
/// Stream descriptors: four input, then four output, 0x20 bytes each.
const SD_BASE: usize = 0x80;
const SD_STRIDE: usize = 0x20;
pub const INPUT_STREAMS: usize = 4;
pub const STREAMS: usize = 8;
const REGS_LEN: usize = SD_BASE + STREAMS * SD_STRIDE;
/// Reads at 0x2000 + n alias register n (WALCLK and the LPIBs' aliases).
const ALIAS: usize = 0x2000;

// Within a stream descriptor.
const SD_CTL: usize = 0x00;
const SD_STS: usize = 0x03;
const SD_LPIB: usize = 0x04;
const SD_CBL: usize = 0x08;
const SD_LVI: usize = 0x0c;
const SD_FIFOW: usize = 0x0e;
const SD_FIFOS: usize = 0x10;
const SD_FMT: usize = 0x12;
const SD_BDPL: usize = 0x18;
const SD_BDPU: usize = 0x1c;

const GCTL_CRST: u32 = 1 << 0;
const INT_GIE: u32 = 1 << 31;
const INT_CIE: u32 = 1 << 30;
const CORBRP_RST: u16 = 1 << 15;
const RIRBWP_RST: u16 = 1 << 15;
const CORBCTL_RUN: u8 = 1 << 1;
const RIRBCTL_RINTCTL: u8 = 1 << 0;
const RIRBCTL_DMAEN: u8 = 1 << 1;
const RIRBSTS_RINTFL: u8 = 1 << 0;
const RIRBSTS_OVERRUN: u8 = 1 << 2;
const ICS_ICB: u16 = 1 << 0;
const ICS_IRV: u16 = 1 << 1;
const SD_CTL_SRST: u32 = 1 << 0;
const SD_CTL_RUN: u32 = 1 << 1;
const SD_STS_BCIS: u8 = 1 << 2;
const SD_STS_DESE: u8 = 1 << 4;
const SD_STS_FIFORDY: u8 = 1 << 5;
/// A buffer descriptor's flags: interrupt on completion.
const BDL_IOC: u32 = 1;
/// The wall clock's rate.
const WALCLK_HZ: u64 = 24_000_000;
/// The most bytes of one buffer descriptor read or written: a second at 192 kHz, 8 channels of
/// 32 bits (a guest's period is a few KiB; anything longer is still timed, its excess unplayed).
const MAX_ENTRY_BYTES: usize = 6 << 20;
/// Seconds of audio the host output ring holds.
const RING_SECONDS: u32 = 1;

/// One register: offset, width, power-on value, bits the guest writes, bits it clears by
/// writing 1.
struct Reg {
    at: usize,
    width: usize,
    reset: u32,
    wmask: u32,
    w1c: u32,
}

const fn reg(at: usize, width: usize, reset: u32, wmask: u32, w1c: u32) -> Reg {
    Reg { at, width, reset, wmask, w1c }
}

/// The global registers (ICH6's, as QEMU's `intel-hda` resets them): 4 output and 4 input
/// streams, 64-bit addressing; 256-entry CORB and RIRB.
const GLOBAL: &[Reg] = &[
    reg(GCAP, 2, 0x4401, 0, 0),
    reg(VMIN, 1, 0x00, 0, 0),
    reg(VMAJ, 1, 0x01, 0, 0),
    reg(OUTPAY, 2, 0x003c, 0, 0),
    reg(INPAY, 2, 0x001d, 0, 0),
    reg(GCTL, 4, 0, 0x0000_0103, 0),
    reg(WAKEEN, 2, 0, 0x7fff, 0),
    reg(STATESTS, 2, 0, 0, 0x7fff),
    reg(GSTS, 2, 0, 0, 0x0002),
    reg(INTCTL, 4, 0, 0xc000_00ff, 0),
    reg(INTSTS, 4, 0, 0, 0),
    reg(WALCLK, 4, 0, 0, 0),
    reg(OLD_SSYNC, 4, 0, 0xff, 0),
    reg(SSYNC, 4, 0, 0xff, 0),
    reg(CORBLBASE, 4, 0, 0xffff_ff80, 0),
    reg(CORBUBASE, 4, 0, 0xffff_ffff, 0),
    reg(CORBWP, 2, 0, 0x00ff, 0),
    reg(CORBRP, 2, 0, 0, 0),
    reg(CORBCTL, 1, 0, 0x03, 0),
    reg(CORBSTS, 1, 0, 0, 0x01),
    reg(CORBSIZE, 1, 0x42, 0, 0),
    reg(RIRBLBASE, 4, 0, 0xffff_ff80, 0),
    reg(RIRBUBASE, 4, 0, 0xffff_ffff, 0),
    reg(RIRBWP, 2, 0, 0, 0),
    reg(RINTCNT, 2, 0, 0x00ff, 0),
    reg(RIRBCTL, 1, 0, 0x07, 0),
    reg(RIRBSTS, 1, 0, 0, 0x05),
    reg(RIRBSIZE, 1, 0x42, 0, 0),
    reg(ICOI, 4, 0, 0xffff_ffff, 0),
    reg(IRII, 4, 0, 0, 0),
    reg(ICS, 2, 0, 0x0001, 0x0002),
    reg(DPLBASE, 4, 0, 0xffff_ff81, 0),
    reg(DPUBASE, 4, 0, 0xffff_ffff, 0),
];

/// One stream descriptor's registers, relative to it.
const STREAM: &[Reg] = &[
    // SRST, RUN, IOCE, FEIE, DEIE; stripe, priority, direction, stream tag.
    reg(SD_CTL, 3, 0, 0x00ff_001f, 0),
    reg(SD_STS, 1, SD_STS_FIFORDY as u32, 0, 0x1c),
    reg(SD_LPIB, 4, 0, 0, 0),
    reg(SD_CBL, 4, 0, 0xffff_ffff, 0),
    reg(SD_LVI, 2, 0, 0x00ff, 0),
    reg(SD_FIFOW, 2, 0x0004, 0x0007, 0),
    reg(SD_FIFOS, 2, 0x00ff, 0, 0),
    reg(SD_FMT, 2, 0, 0x7f7f, 0),
    reg(SD_BDPL, 4, 0, 0xffff_ff80, 0),
    reg(SD_BDPU, 4, 0, 0xffff_ffff, 0),
];

/// The register block as bytes, with each byte's write and write-1-to-clear masks.
struct Regs {
    bytes: [u8; REGS_LEN],
    reset: [u8; REGS_LEN],
    wmask: [u8; REGS_LEN],
    w1c: [u8; REGS_LEN],
}

impl Regs {
    fn new() -> Regs {
        let mut r = Regs { bytes: [0; REGS_LEN], reset: [0; REGS_LEN], wmask: [0; REGS_LEN], w1c: [0; REGS_LEN] };
        let streams = (0..STREAMS).flat_map(|i| STREAM.iter().map(move |g| (SD_BASE + i * SD_STRIDE, g)));
        for (base, g) in GLOBAL.iter().map(|g| (0, g)).chain(streams) {
            for b in 0..g.width {
                let shift = 8 * b;
                r.reset[base + g.at + b] = (g.reset >> shift) as u8;
                r.wmask[base + g.at + b] = (g.wmask >> shift) as u8;
                r.w1c[base + g.at + b] = (g.w1c >> shift) as u8;
            }
        }
        r.bytes = r.reset;
        r
    }

    fn get(&self, at: usize, width: usize) -> u32 {
        (0..width).fold(0, |v, b| v | u32::from(self.bytes[at + b]) << (8 * b))
    }

    fn set(&mut self, at: usize, width: usize, v: u32) {
        for b in 0..width {
            self.bytes[at + b] = (v >> (8 * b)) as u8;
        }
    }

    fn u8(&self, at: usize) -> u8 {
        self.bytes[at]
    }

    fn u16(&self, at: usize) -> u16 {
        self.get(at, 2) as u16
    }

    fn u32(&self, at: usize) -> u32 {
        self.get(at, 4)
    }

    fn addr(&self, lo: usize, hi: usize) -> u64 {
        u64::from(self.u32(hi)) << 32 | u64::from(self.u32(lo))
    }

    /// The guest's write of `data` at `at`, through the masks.
    fn write(&mut self, at: usize, data: &[u8]) {
        for (i, &v) in data.iter().enumerate() {
            let a = at + i;
            if a >= REGS_LEN {
                break;
            }
            let (m, c) = (self.wmask[a], self.w1c[a]);
            self.bytes[a] = (self.bytes[a] & !m | v & m) & !(v & c);
        }
    }
}

/// A stream's DMA state beside its registers.
#[derive(Default)]
struct Stream {
    running: bool,
    /// When the next buffer descriptor's time starts.
    cursor: Option<Instant>,
    /// The buffer descriptor that moves next.
    entry: u32,
    /// Output: the host ring this stream plays into, while it runs.
    ring: Option<Arc<Ring>>,
    /// Capture: reads the injection's ring at the stream's rate, for one (generation, ring rate,
    /// stream rate).
    inject_reader: Option<((u64, u32, u32), Reader)>,
}

/// How the controller reaches the host's audio: the real one, or (in tests) a log.
pub trait AudioSink: Send {
    fn send(&mut self, cmd: Command);
}

impl AudioSink for Host {
    fn send(&mut self, cmd: Command) {
        Host::send(self, cmd);
    }
}

/// The controller's state: registers, codec, streams. Every method runs under the device's lock.
pub struct State {
    regs: Regs,
    codec: Codec,
    streams: [Stream; STREAMS],
    /// The wall clock's zero.
    epoch: Instant,
    /// The interrupt line's level as last driven.
    level: bool,
    opts: Options,
    host: Option<Box<dyn AudioSink>>,
    tap: Arc<Tap>,
    inject: Arc<Inject>,
    /// Reused for every buffer descriptor: guest bytes and stereo frames.
    bytes: Vec<u8>,
    frames: Vec<audio::Frame>,
}

impl State {
    pub fn new(opts: Options, host: Option<Box<dyn AudioSink>>, tap: Arc<Tap>, inject: Arc<Inject>, now: Instant) -> State {
        State {
            regs: Regs::new(),
            codec: Codec::default(),
            streams: Default::default(),
            epoch: now,
            level: false,
            opts,
            host,
            tap,
            inject,
            bytes: Vec::new(),
            frames: Vec::new(),
        }
    }

    /// The line's level now; the caller drives the line when it changed.
    pub fn level(&self) -> bool {
        self.level
    }

    pub fn codec(&self) -> &Codec {
        &self.codec
    }

    /// A read of `data.len()` bytes at `offset` in BAR0.
    pub fn read(&self, offset: u64, data: &mut [u8], now: Instant) {
        let mut at = offset as usize;
        if (ALIAS..ALIAS + REGS_LEN).contains(&at) {
            at -= ALIAS;
        }
        let walclk = self.walclk(now);
        for (i, b) in data.iter_mut().enumerate() {
            let a = at + i;
            *b = match a {
                WALCLK..=0x33 => (walclk >> (8 * (a - WALCLK))) as u8,
                _ if a < REGS_LEN => self.regs.bytes[a],
                _ => 0,
            };
        }
    }

    fn walclk(&self, now: Instant) -> u32 {
        let ns = now.saturating_duration_since(self.epoch).as_nanos() as u64;
        (ns.wrapping_mul(WALCLK_HZ / 1_000_000) / 1000) as u32
    }

    /// A write of `data` at `offset` in BAR0; true when a stream started or stopped (the
    /// worker's schedule changed).
    pub fn write(&mut self, offset: u64, data: &[u8], mem: &GuestRam, now: Instant) -> bool {
        let at = offset as usize;
        if at >= REGS_LEN || data.is_empty() {
            return false;
        }
        let end = (at + data.len()).min(REGS_LEN);
        let touches = |reg: usize, width: usize| at < reg + width && reg < end;
        let byte = |reg: usize| (reg >= at && reg < end).then(|| data[reg - at]);
        let gctl = self.regs.u32(GCTL);
        let corbrp_hi = byte(CORBRP + 1);
        let rirbwp_hi = byte(RIRBWP + 1);
        let ctl_before: [u32; STREAMS] = std::array::from_fn(|i| self.regs.get(sd(i) + SD_CTL, 3));
        self.regs.write(at, &data[..end - at]);
        let mut schedule = false;

        if touches(GCTL, 4) {
            let now_crst = self.regs.u32(GCTL) & GCTL_CRST;
            if gctl & GCTL_CRST != 0 && now_crst == 0 {
                // Into reset: everything but GCTL itself goes back to power-on.
                schedule |= self.reset_controller();
            } else if gctl & GCTL_CRST == 0 && now_crst != 0 {
                // Out of reset: the codec at address 0 asks for a state change.
                self.regs.set(STATESTS, 2, 1);
            }
        }
        if self.regs.u32(GCTL) & GCTL_CRST == 0 {
            // Held in reset, only GCTL answers.
            self.update_irq();
            return schedule;
        }
        if let Some(hi) = corbrp_hi {
            // CORBRP's reset bit: set, the read pointer goes to 0 and the bit reads back set.
            let v = if u16::from(hi) << 8 & CORBRP_RST != 0 { CORBRP_RST } else { self.regs.u16(CORBRP) & 0xff };
            self.regs.set(CORBRP, 2, u32::from(v));
        }
        if rirbwp_hi.is_some_and(|hi| u16::from(hi) << 8 & RIRBWP_RST != 0) {
            self.regs.set(RIRBWP, 2, 0);
        }
        if touches(CORBWP, 2) || touches(CORBCTL, 1) || touches(RIRBSTS, 1) {
            self.run_corb(mem);
        }
        if touches(ICS, 2) && byte(ICS).is_some_and(|b| u16::from(b) & ICS_ICB != 0) {
            let resp = self.codec_command(self.regs.u32(ICOI));
            self.regs.set(IRII, 4, resp.unwrap_or(0));
            let ics = self.regs.u16(ICS) & !ICS_ICB | ICS_IRV;
            self.regs.set(ICS, 2, u32::from(ics));
        }
        for (i, before) in ctl_before.into_iter().enumerate() {
            if !touches(sd(i) + SD_CTL, 3) {
                continue;
            }
            let ctl = self.regs.get(sd(i) + SD_CTL, 3);
            if ctl & SD_CTL_SRST != 0 {
                if before & SD_CTL_SRST == 0 {
                    schedule |= self.reset_stream(i);
                }
                // In reset the stream doesn't run; SRST reads back set.
                self.regs.set(sd(i) + SD_CTL, 3, ctl & !SD_CTL_RUN);
                continue;
            }
            match (before & SD_CTL_RUN != 0, ctl & SD_CTL_RUN != 0) {
                (false, true) => {
                    self.start_stream(i, now);
                    schedule = true;
                }
                (true, false) => {
                    self.stop_stream(i);
                    schedule = true;
                }
                _ => {}
            }
        }
        self.update_irq();
        schedule
    }

    fn reset_controller(&mut self) -> bool {
        let running = self.streams.iter().any(|s| s.running);
        for i in 0..STREAMS {
            self.stop_stream(i);
            self.streams[i] = Stream::default();
        }
        let gctl = self.regs.u32(GCTL);
        self.regs.bytes = self.regs.reset;
        self.regs.set(GCTL, 4, gctl);
        self.codec = Codec::default();
        running
    }

    fn reset_stream(&mut self, i: usize) -> bool {
        let running = self.streams[i].running;
        self.stop_stream(i);
        self.streams[i] = Stream::default();
        let base = sd(i);
        let ctl = self.regs.get(base + SD_CTL, 3);
        self.regs.bytes[base..base + SD_STRIDE].copy_from_slice(&self.regs.reset[base..base + SD_STRIDE]);
        self.regs.set(base + SD_CTL, 3, ctl);
        running
    }

    /// The codec's response to a CORB or immediate command; None for an address with no codec.
    fn codec_command(&mut self, verb: u32) -> Option<u32> {
        (verb >> 28 == 0).then(|| self.codec.command(verb & 0x0fff_ffff))
    }

    /// Sends every verb between CORBRP and CORBWP to the codec, each response into the RIRB.
    fn run_corb(&mut self, mem: &GuestRam) {
        if self.regs.u8(CORBCTL) & CORBCTL_RUN == 0 {
            return;
        }
        let corb = self.regs.addr(CORBLBASE, CORBUBASE);
        let rirb = self.regs.addr(RIRBLBASE, RIRBUBASE);
        let mut answered = false;
        loop {
            let rp = self.regs.u16(CORBRP) & 0xff;
            let wp = self.regs.u16(CORBWP) & 0xff;
            if self.regs.u16(CORBRP) & CORBRP_RST != 0 || rp == wp {
                break;
            }
            let rp = (rp + 1) & 0xff;
            self.regs.set(CORBRP, 2, u32::from(rp));
            let Some(verb) = corb.checked_add(u64::from(rp) * 4).and_then(|at| mem.read_u32(at).ok()) else { continue };
            let Some(resp) = self.codec_command(verb) else { continue };
            if self.regs.u8(RIRBCTL) & RIRBCTL_DMAEN == 0 {
                continue;
            }
            let wp = (self.regs.u16(RIRBWP).wrapping_add(1)) & 0xff;
            // A guest base so high the entry's address wraps is a bad address: the response is dropped.
            let Some(entry) = rirb.checked_add(u64::from(wp) * 8) else { continue };
            let ex = verb >> 28;
            let mut b = [0u8; 8];
            b[..4].copy_from_slice(&resp.to_le_bytes());
            b[4..].copy_from_slice(&ex.to_le_bytes());
            if mem.write(entry, &b).is_err() {
                continue;
            }
            self.regs.set(RIRBWP, 2, u32::from(wp));
            answered = true;
        }
        if answered && self.regs.u8(RIRBCTL) & RIRBCTL_RINTCTL != 0 {
            self.regs.bytes[RIRBSTS] |= RIRBSTS_RINTFL;
        }
    }

    /// Recomputes INTSTS and the line: a stream's bit while its STS has a completion (BCIS), the
    /// controller's while the RIRB has a response or overrun or a codec's wake is enabled.
    fn update_irq(&mut self) {
        let mut sts = 0u32;
        for i in 0..STREAMS {
            if self.regs.u8(sd(i) + SD_STS) & (SD_STS_BCIS | SD_STS_DESE) != 0 {
                sts |= 1 << i;
            }
        }
        if self.regs.u8(RIRBSTS) & (RIRBSTS_RINTFL | RIRBSTS_OVERRUN) != 0 || self.regs.u16(STATESTS) & self.regs.u16(WAKEEN) != 0 {
            sts |= INT_CIE;
        }
        let intctl = self.regs.u32(INTCTL);
        if sts & intctl != 0 {
            sts |= INT_GIE;
        }
        self.regs.set(INTSTS, 4, sts);
        self.level = sts & INT_GIE != 0 && intctl & INT_GIE != 0;
    }

    fn is_output(i: usize) -> bool {
        i >= INPUT_STREAMS
    }

    fn format(&self, i: usize) -> Option<StreamFormat> {
        StreamFormat::decode(self.regs.u16(sd(i) + SD_FMT)).filter(|f| f.byte_rate() > 0)
    }

    fn tag(&self, i: usize) -> u8 {
        (self.regs.get(sd(i) + SD_CTL, 3) >> 20) as u8 & 0xf
    }

    fn start_stream(&mut self, i: usize, now: Instant) {
        let s = &mut self.streams[i];
        s.running = true;
        s.cursor = Some(now);
        let Some(f) = self.format(i) else { return };
        if Self::is_output(i) && self.opts.output && self.codec.bound(true, self.tag(i)).is_some() && self.host.is_some() {
            let ring = Arc::new(Ring::new((f.rate * RING_SECONDS) as usize, f.rate));
            let buffer_frames = (self.regs.u32(sd(i) + SD_CBL) / f.frame_bytes().max(1)) as usize;
            self.streams[i].ring = Some(ring.clone());
            if let Some(h) = self.host.as_mut() {
                h.send(Command::Open { direction: Direction::Output, ring, buffer_frames });
            }
        }
    }

    fn stop_stream(&mut self, i: usize) {
        let s = &mut self.streams[i];
        s.running = false;
        s.cursor = None;
        if s.ring.take().is_some()
            && let Some(h) = self.host.as_mut()
        {
            h.send(Command::Close(Direction::Output));
        }
    }

    /// Moves every buffer descriptor whose time has come; returns when the next one is due (None:
    /// nothing runs).
    pub fn service(&mut self, mem: &GuestRam, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        for i in 0..STREAMS {
            if let Some(due) = self.service_stream(i, mem, now) {
                next = Some(next.map_or(due, |n| n.min(due)));
            }
        }
        self.update_irq();
        next
    }

    fn service_stream(&mut self, i: usize, mem: &GuestRam, now: Instant) -> Option<Instant> {
        if !self.streams[i].running {
            return None;
        }
        let f = self.format(i)?;
        let base = sd(i);
        let bdl = self.regs.addr(base + SD_BDPL, base + SD_BDPU);
        let cbl = self.regs.u32(base + SD_CBL);
        let lvi = u32::from(self.regs.u16(base + SD_LVI) & 0xff);
        // At most one pass over the list per call (and a look at the entry after it), so a list
        // of empty entries can't spin.
        for _ in 0..=lvi + 1 {
            let cursor = self.streams[i].cursor.unwrap_or(now);
            let entry = self.streams[i].entry.min(lvi);
            // An entry address that wraps is as bad as one outside RAM: the stream makes no progress.
            // (The whole 16-byte entry must fit: its length and flags are read at +8 and +12.)
            let at = bdl.checked_add(u64::from(entry) * 16).filter(|at| at.checked_add(16).is_some())?;
            let (Ok(addr), Ok(len), Ok(flags)) = (mem.read_u64(at), mem.read_u32(at + 8), mem.read_u32(at + 12)) else {
                return None;
            };
            if len == 0 {
                // An empty entry would never take time: a descriptor error, and the stream stops
                // (instead of the worker spinning on it).
                self.regs.bytes[base + SD_STS] |= SD_STS_DESE;
                self.stop_stream(i);
                return None;
            }
            let length = Duration::from_nanos(u64::from(len) * 1_000_000_000 / f.byte_rate());
            let end = cursor + length;
            if end > now {
                return Some(end);
            }
            self.transfer(i, f, addr, len as usize, mem, end - length);
            // Late by less than the whole buffer: the next entry starts where this one ended, so
            // the stream keeps its nominal rate (the guest's lists split periods at page
            // boundaries into entries as short as one frame, and resetting on every wake that
            // came later than such an entry lost a few ms per pass: #2094). Late by more (the
            // host descheduled this thread): this one now and the rest at the stream's rate from
            // here, never a burst of more than one buffer.
            let buffer = Duration::from_nanos(u64::from(cbl) * 1_000_000_000 / f.byte_rate()).max(length);
            self.streams[i].cursor = Some(if now.saturating_duration_since(end) > buffer { now } else { end });
            let lpib = self.regs.u32(base + SD_LPIB).wrapping_add(len);
            let lpib = if cbl != 0 && lpib >= cbl { lpib % cbl } else { lpib };
            self.regs.set(base + SD_LPIB, 4, lpib);
            let dpl = self.regs.u32(DPLBASE);
            if dpl & 1 != 0 {
                let pos = (u64::from(self.regs.u32(DPUBASE)) << 32 | u64::from(dpl & !0x7f)) + i as u64 * 8;
                let _ = mem.write(pos, &lpib.to_le_bytes());
            }
            if flags & BDL_IOC != 0 {
                self.regs.bytes[base + SD_STS] |= SD_STS_BCIS;
            }
            self.streams[i].entry = if entry >= lvi { 0 } else { entry + 1 };
        }
        Some(self.streams[i].cursor.unwrap_or(now))
    }

    /// One buffer descriptor's audio: played from guest memory, or captured into it.
    fn transfer(&mut self, i: usize, f: StreamFormat, addr: u64, len: usize, mem: &GuestRam, starts: Instant) {
        let len = len.min(MAX_ENTRY_BYTES);
        let format = match f.bits {
            16 => Format::S16,
            20 | 24 | 32 => Format::S32,
            _ => return,
        };
        if Self::is_output(i) {
            let tapping = self.tap.is_active();
            let ring = self.streams[i].ring.clone();
            if !tapping && ring.is_none() {
                return;
            }
            self.bytes.clear();
            if mem.read_append(addr, len, &mut self.bytes).is_err() {
                return;
            }
            let channels = f.channels.min(2);
            let gain = self.codec.bound(true, self.tag(i)).map_or([1.0; 2], |c| c.gain());
            let data = narrow(&mut self.bytes, f);
            if tapping {
                let t = sim_hostclock::mono_ns().saturating_sub(Instant::now().saturating_duration_since(starts).as_nanos() as u64);
                self.tap.offer_at(PcmFormat { rate: f.rate, channels, format }, data, t);
            }
            if let Some(ring) = ring {
                self.frames.clear();
                audio::decode(format, usize::from(channels), data, &mut self.frames);
                for fr in &mut self.frames {
                    fr[0] *= gain[0];
                    fr[1] *= gain[1];
                }
                ring.push_all(&self.frames);
            }
        } else {
            self.record(i, f, format, len);
            let _ = mem.write(addr, &self.bytes);
        }
    }

    /// Capture: `len` bytes of the injected audio (gRPC `injectAudio`), or silence.
    fn record(&mut self, i: usize, f: StreamFormat, format: Format, len: usize) {
        self.bytes.clear();
        let channels = usize::from(f.channels.min(2));
        if f.channels <= 2
            && let Some((generation, ring)) = self.inject.current()
        {
            let (rate, key) = (ring.rate(), (generation, ring.rate(), f.rate));
            let s = &mut self.streams[i];
            if s.inject_reader.as_ref().is_none_or(|(k, _)| *k != key) {
                let prime = (rate / 50).max(1) as usize;
                s.inject_reader = Some((key, Reader::new(f.rate, prime, (rate / 2) as usize)));
            }
            if let Some((_, reader)) = s.inject_reader.as_mut() {
                self.frames.clear();
                self.frames.resize(len / f.frame_bytes() as usize, [0.0; 2]);
                reader.read(&ring, &mut self.frames);
                audio::encode(format, channels, &self.frames, &mut self.bytes);
            }
        }
        self.bytes.resize(len, 0);
    }
}

/// Keeps the first two channels of each frame of `bytes` (the codec is stereo; a guest asking for
/// more gets them dropped) and returns them.
fn narrow(bytes: &mut Vec<u8>, f: StreamFormat) -> &[u8] {
    if f.channels > 2 {
        let (frame, keep) = (f.frame_bytes() as usize, 2 * f.sample_bytes() as usize);
        let n = bytes.len() / frame;
        for k in 0..n {
            bytes.copy_within(k * frame..k * frame + keep, k * keep);
        }
        bytes.truncate(n * keep);
    }
    bytes
}

/// Stream descriptor `i`'s offset.
const fn sd(i: usize) -> usize {
    SD_BASE + i * SD_STRIDE
}

struct Shared {
    state: Mutex<State>,
    /// The worker waits here for the next buffer descriptor or a stream starting.
    wake: Condvar,
    stop: std::sync::atomic::AtomicBool,
    mem: Arc<GuestRam>,
    irq: Arc<dyn IrqLine>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drives the line to the state's level when it changed.
    fn sync_irq(&self, state: &State, before: bool) {
        if state.level() != before {
            self.irq.set(state.level());
        }
    }
}

/// The controller on BAR0, and the thread that moves its streams' audio.
pub struct IntelHda {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl IntelHda {
    /// A controller with its codec, interrupting on `irq`; `opts` says what reaches the host.
    pub fn new(mem: Arc<GuestRam>, irq: Arc<dyn IrqLine>, opts: Options, tap: Arc<Tap>, inject: Arc<Inject>) -> std::io::Result<IntelHda> {
        tap.set_card(true);
        let host = opts.output.then(|| Box::new(Host::new(opts.verbose)) as Box<dyn AudioSink>);
        let state = State::new(opts, host, tap, inject, Instant::now());
        let shared = Arc::new(Shared { state: Mutex::new(state), wake: Condvar::new(), stop: Default::default(), mem, irq });
        let s = shared.clone();
        let worker = std::thread::Builder::new().name("intel-hda".into()).spawn(move || {
            crate::device_thread();
            let mut state = s.lock();
            while !s.stop.load(std::sync::atomic::Ordering::Relaxed) {
                let before = state.level();
                let next = state.service(&s.mem, Instant::now());
                s.sync_irq(&state, before);
                state = match next {
                    Some(at) => {
                        s.wake.wait_timeout(state, at.saturating_duration_since(Instant::now())).unwrap_or_else(|e| e.into_inner()).0
                    }
                    None => s.wake.wait(state).unwrap_or_else(|e| e.into_inner()),
                };
            }
        })?;
        Ok(IntelHda { shared, worker: Some(worker) })
    }
}

impl Drop for IntelHda {
    fn drop(&mut self) {
        self.shared.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        drop(self.shared.lock());
        self.shared.wake.notify_all();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

impl MmioDevice for IntelHda {
    fn read(&self, offset: u64, data: &mut [u8]) {
        self.shared.lock().read(offset, data, Instant::now());
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let mut state = self.shared.lock();
        let before = state.level();
        let schedule = state.write(offset, data, &self.shared.mem, Instant::now());
        self.shared.sync_irq(&state, before);
        drop(state);
        if schedule {
            self.shared.wake.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::hda_codec::{NID_AFG, NID_DAC};
    use crate::ram_reports::Reports;

    const RAM: u64 = 0x4000_0000;
    const CORB: u64 = RAM + 0x1000;
    const RIRB: u64 = RAM + 0x2000;
    const POSBUF: u64 = RAM + 0x3000;
    const BDL: u64 = RAM + 0x4000;
    const BUF: u64 = RAM + 0x10000;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    impl AudioSink for Log {
        fn send(&mut self, cmd: Command) {
            let s = match cmd {
                Command::Open { direction, ring, buffer_frames } => format!("open {direction:?} {} Hz {buffer_frames}", ring.rate()),
                Command::Close(d) => format!("close {d:?}"),
            };
            self.0.lock().expect("lock").push(s);
        }
    }

    impl Log {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.0.lock().expect("lock"))
        }
    }

    struct Rig {
        s: State,
        mem: Arc<GuestRam>,
        t0: Instant,
        log: Log,
        tap: Arc<Tap>,
    }

    impl Rig {
        fn new(opts: Options) -> Rig {
            let t0 = Instant::now();
            let log = Log::default();
            let tap = Arc::new(Tap::default());
            let s = State::new(opts, Some(Box::new(log.clone())), tap.clone(), Arc::default(), t0);
            Rig { s, mem: Arc::new(GuestRam::new(RAM, 1 << 20).expect("ram")), t0, log, tap }
        }

        fn w(&mut self, at: usize, width: usize, v: u32) -> bool {
            self.w_at(at, width, v, self.t0)
        }

        fn w_at(&mut self, at: usize, width: usize, v: u32, now: Instant) -> bool {
            self.s.write(at as u64, &v.to_le_bytes()[..width], &self.mem, now)
        }

        fn r(&self, at: usize, width: usize) -> u32 {
            let mut b = [0u8; 4];
            self.s.read(at as u64, &mut b[..width], self.t0);
            u32::from_le_bytes(b)
        }

        /// What the driver does at probe (`snd_hdac_bus_init_chip`): reset, interrupts, rings.
        fn init(&mut self) {
            self.w(GCTL, 4, 0);
            self.w(GCTL, 4, 1);
            self.w(STATESTS, 2, 0x7fff);
            self.w(CORBLBASE, 4, CORB as u32);
            self.w(CORBUBASE, 4, 0);
            self.w(CORBRP, 2, 0x8000);
            self.w(CORBRP, 2, 0);
            self.w(CORBCTL, 1, 0x02);
            self.w(RIRBLBASE, 4, RIRB as u32);
            self.w(RIRBUBASE, 4, 0);
            self.w(RIRBWP, 2, 0x8000);
            self.w(RINTCNT, 2, 1);
            self.w(RIRBCTL, 1, 0x03);
            self.w(INTCTL, 4, INT_GIE | INT_CIE | 0xff);
        }

        /// Queues `verbs` in the CORB after the write pointer and rings the doorbell; returns the
        /// RIRB's new entries.
        fn send(&mut self, verbs: &[u32]) -> Vec<(u32, u32)> {
            let mut wp = self.r(CORBWP, 2);
            let rp0 = self.r(RIRBWP, 2);
            for v in verbs {
                wp = (wp + 1) & 0xff;
                self.mem.write(CORB + u64::from(wp) * 4, &v.to_le_bytes()).expect("guest ram");
            }
            self.w(CORBWP, 2, wp);
            let rp1 = self.r(RIRBWP, 2);
            let mut out = Vec::new();
            let mut i = rp0;
            while i != rp1 {
                i = (i + 1) & 0xff;
                let e = RIRB + u64::from(i) * 8;
                out.push((self.mem.read_u32(e).expect("guest ram"), self.mem.read_u32(e + 4).expect("guest ram")));
            }
            out
        }
    }

    fn verb(nid: u8, v: u32, payload: u32) -> u32 {
        u32::from(nid) << 20 | v << 8 | payload
    }

    #[test]
    fn resets_and_reports_the_ich6_and_its_codec() {
        let mut r = Rig::new(Options::default());
        assert_eq!(r.r(GCAP, 2), 0x4401, "4 output, 4 input streams, 64-bit");
        assert_eq!((r.r(VMAJ, 1), r.r(VMIN, 1), r.r(OUTPAY, 2), r.r(INPAY, 2)), (1, 0, 0x3c, 0x1d));
        assert_eq!((r.r(CORBSIZE, 1), r.r(RIRBSIZE, 1)), (0x42, 0x42), "256 entries");
        assert_eq!(r.r(STATESTS, 2), 0, "in reset no codec has spoken");
        r.w(GCTL, 4, 1);
        assert_eq!(r.r(GCTL, 4), 1, "CRST reads back");
        assert_eq!(r.r(STATESTS, 2), 1, "the codec at address 0");
        r.w(STATESTS, 2, 1);
        assert_eq!(r.r(STATESTS, 2), 0, "write 1 to clear");
        r.w(INTCTL, 4, 0xffff_ffff);
        assert_eq!(r.r(INTCTL, 4), 0xc000_00ff);
        r.w(GCAP, 2, 0);
        assert_eq!(r.r(GCAP, 2), 0x4401, "read only");
        // Back into reset: registers return to power-on.
        r.w(GCTL, 4, 0);
        assert_eq!((r.r(GCTL, 4), r.r(INTCTL, 4)), (0, 0));
        // Stream descriptors: FIFORDY at reset; the fifth (first output) at 0x100.
        assert_eq!(r.r(sd(4) + SD_STS, 1), 0x20);
        assert_eq!(sd(4), 0x100);
    }

    #[test]
    fn corb_verbs_answer_through_the_rirb_with_an_interrupt() {
        let mut r = Rig::new(Options::default());
        r.init();
        assert!(!r.s.level(), "nothing pending after init");
        let reports = Reports::watch(&r.mem, &[]);
        // Root vendor ID, the AFG's node count, an unknown verb, a verb to codec address 2.
        let got = r.send(&[verb(0, 0xf00, 0x00), verb(NID_AFG, 0xf00, 0x04), verb(NID_AFG, 0xf7f, 0), 2 << 28 | verb(0, 0xf00, 0)]);
        assert_eq!(got, [(0x1af4_0022, 0), (0x0002_0004, 0), (0, 0)], "no codec at address 2: no response");
        reports.wrote(&[RIRB + 8, RIRB + 16]);
        assert_eq!(r.r(CORBRP, 2), 4, "the read pointer caught up");
        assert_eq!(r.r(RIRBSTS, 1) & 1, 1, "RINTFL");
        assert_eq!(r.r(INTSTS, 4), INT_GIE | INT_CIE);
        assert!(r.s.level());
        r.w(RIRBSTS, 1, 1);
        assert!(!r.s.level(), "acknowledged");
        // RIRBWP's reset: the next response lands in entry 1 again.
        r.w(RIRBWP, 2, 0x8000);
        assert_eq!(r.r(RIRBWP, 2), 0);
        assert_eq!(r.send(&[verb(0, 0xf00, 0x02)]), [(0x0010_0101, 0)]);
        assert_eq!(r.r(RIRBWP, 2), 1);
        // CORBRP's reset reads back set and pins the pointer at 0.
        r.w(CORBRP, 2, 0x8000);
        assert_eq!(r.r(CORBRP, 2), 0x8000);
        r.w(CORBRP, 2, 0);
        assert_eq!(r.r(CORBRP, 2), 0);
        // Stopped CORB DMA consumes nothing.
        r.w(CORBCTL, 1, 0);
        r.mem.write(CORB + 4, &verb(0, 0xf00, 0).to_le_bytes()).expect("guest ram");
        r.w(CORBWP, 2, 1);
        assert_eq!(r.r(CORBRP, 2), 0);
        r.w(CORBCTL, 1, 2);
        assert_eq!(r.r(CORBRP, 2), 1, "runs once started");
    }

    #[test]
    fn a_late_wake_after_a_one_frame_entry_keeps_the_stream_rate() {
        // The guest's lists split a period at a page boundary: here a 4-byte entry (one frame)
        // and a 1916-byte one, 48 kHz stereo S16 (192 bytes a ms), 10 ms in all (#2094).
        let mut r = Rig::new(Options::default());
        r.init();
        for (k, (at, len)) in [(0u64, 4u32), (4, 1916)].into_iter().enumerate() {
            let k = k as u64;
            r.mem.write(BDL + k * 16, &(BUF + at).to_le_bytes()).expect("guest ram");
            r.mem.write(BDL + k * 16 + 8, &len.to_le_bytes()).expect("guest ram");
            r.mem.write(BDL + k * 16 + 12, &u32::from(k == 1).to_le_bytes()).expect("guest ram");
        }
        let base = sd(0);
        r.w(base + SD_BDPL, 4, BDL as u32);
        r.w(base + SD_CBL, 4, 1920);
        r.w(base + SD_LVI, 2, 1);
        r.w(base + SD_FMT, 2, 0x0011);
        r.w(base + SD_CTL, 4, 2 << 20 | 1 << 2 | SD_CTL_RUN);
        let one_frame = Duration::from_nanos(4 * 1_000_000_000 / 192_000);
        let rest = Duration::from_nanos(1916 * 1_000_000_000 / 192_000);
        // The worker wakes 3 ms late, far later than the one-frame entry but within the buffer:
        // the next entry still ends where the timeline says, so no time is lost.
        let late = r.t0 + Duration::from_millis(3);
        assert_eq!(r.s.service(&r.mem, late), Some(r.t0 + one_frame + rest));
        assert_eq!(r.r(base + SD_LPIB, 4), 4);
        // Every pass the same: after 100 passes the stream is still on its nominal clock.
        let mut due = r.t0 + one_frame + rest;
        for _ in 0..100 {
            r.s.service(&r.mem, due);
            due = r.s.service(&r.mem, due + Duration::from_millis(3)).expect("running");
        }
        assert_eq!(due, r.t0 + (one_frame + rest) * 101);
    }

    #[test]
    fn immediate_commands_answer_in_irii() {
        let mut r = Rig::new(Options::default());
        r.init();
        r.w(ICOI, 4, verb(0, 0xf00, 0x00));
        r.w(ICS, 2, 1);
        assert_eq!((r.r(IRII, 4), r.r(ICS, 2)), (0x1af4_0022, ICS_IRV.into()));
        r.w(ICS, 2, ICS_IRV.into());
        assert_eq!(r.r(ICS, 2), 0, "IRV clears by writing 1");
    }

    /// A playback stream on output descriptor 0 (stream 4), tag 1, 48 kHz stereo S16: two 960-byte
    /// periods (5 ms each), both interrupting.
    fn setup_playback(r: &mut Rig) {
        r.init();
        r.send(&[verb(NID_DAC, 0x706, 0x10), NID_DAC_FMT]);
        r.w(RIRBSTS, 1, 1);
        for (k, fill) in [(0u64, 0x10u8), (1, 0x20)] {
            r.mem.write(BDL + k * 16, &(BUF + k * 960).to_le_bytes()).expect("guest ram");
            r.mem.write(BDL + k * 16 + 8, &960u32.to_le_bytes()).expect("guest ram");
            r.mem.write(BDL + k * 16 + 12, &1u32.to_le_bytes()).expect("guest ram");
            r.mem.write(BUF + k * 960, &[fill; 960]).expect("guest ram");
        }
        let base = sd(4);
        r.w(base + SD_BDPL, 4, BDL as u32);
        r.w(base + SD_CBL, 4, 1920);
        r.w(base + SD_LVI, 2, 1);
        r.w(base + SD_FMT, 2, 0x0011);
        r.w(DPLBASE, 4, POSBUF as u32 | 1);
    }

    const NID_DAC_FMT: u32 = (NID_DAC as u32) << 20 | 0x2 << 16 | 0x0011;

    #[test]
    fn playback_moves_one_period_per_period_with_its_interrupt() {
        let mut r = Rig::new(Options { output: true, ..Options::default() });
        setup_playback(&mut r);
        let base = sd(4);
        let t0 = r.t0;
        // Tag 1, IOCE, RUN.
        assert!(r.w_at(base + SD_CTL, 4, 1 << 20 | 1 << 2 | SD_CTL_RUN, t0), "the worker reschedules");
        assert_eq!(r.log.take(), ["open Output 48000 Hz 480"]);
        let ms = |n: u64| t0 + Duration::from_millis(n);
        assert_eq!(r.s.service(&r.mem, ms(1)), Some(ms(5)), "the first period ends at 5 ms");
        assert_eq!(r.r(base + SD_LPIB, 4), 0);
        assert!(!r.s.level());
        let reports = Reports::watch(&r.mem, &[]);
        assert_eq!(r.s.service(&r.mem, ms(5)), Some(ms(10)));
        reports.wrote(&[POSBUF + 4 * 8]);
        assert_eq!(r.r(base + SD_LPIB, 4), 960, "on the period boundary");
        assert_eq!(r.mem.read_u32(POSBUF + 4 * 8).expect("guest ram"), 960, "and in the position buffer");
        assert_eq!(r.r(base + SD_STS, 1) & SD_STS_BCIS as u32, SD_STS_BCIS as u32);
        assert_eq!(r.r(INTSTS, 4), INT_GIE | 1 << 4);
        assert!(r.s.level());
        let ring = r.s.streams[4].ring.clone().expect("playing");
        assert_eq!(ring.len(), 240, "960 bytes of stereo S16");
        assert_eq!(ring.pop().map(|f| f[0]), Some(f32::from(i16::from_le_bytes([0x10, 0x10])) / 32_768.0));
        r.w(base + SD_STS, 1, SD_STS_BCIS.into());
        assert!(!r.s.level(), "acknowledged");
        // The second period wraps LPIB at CBL and the list back to entry 0.
        r.s.service(&r.mem, ms(10));
        assert_eq!(r.r(base + SD_LPIB, 4), 0);
        assert_eq!(r.s.streams[4].entry, 0);
        // Far behind: one period now, the next a period later, not a burst.
        assert_eq!(r.s.service(&r.mem, ms(100)), Some(ms(105)));
        assert_eq!(r.r(base + SD_LPIB, 4), 960);
        // Stop: the host stream closes and nothing is due.
        assert!(r.w_at(base + SD_CTL, 4, 1 << 20, ms(101)));
        assert_eq!(r.log.take(), ["close Output"]);
        assert_eq!(r.s.service(&r.mem, ms(200)), None);
    }

    #[test]
    fn the_tap_gets_what_the_guest_plays_even_muted_or_without_a_host() {
        use crate::audio::tap::{Container, Sink};
        let mut r = Rig::new(Options::default());
        setup_playback(&mut r);
        // Master muted, as the guest's mixer may leave it.
        r.send(&[(NID_DAC as u32) << 20 | 0x3 << 16 | 0xb080]);
        let out = Arc::new(Mutex::new(Vec::new()));
        struct W(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for W {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("lock").extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        r.tap.start(Sink::Stream(Box::new(W(out.clone()))), Container::Raw).expect("start");
        let base = sd(4);
        r.w(base + SD_CTL, 4, 1 << 20 | SD_CTL_RUN);
        assert!(r.log.take().is_empty(), "no host output with -no-audio");
        r.s.service(&r.mem, r.t0 + Duration::from_millis(10));
        let status = r.tap.stop().expect("running");
        assert_eq!(status.format.map(|f| (f.rate, f.channels, f.format)), Some((48_000, 2, Format::S16)));
        let got = out.lock().expect("lock").clone();
        assert_eq!(got.len(), 1920);
        assert!(got[..960].iter().all(|&b| b == 0x10) && got[960..].iter().all(|&b| b == 0x20));
    }

    #[test]
    fn capture_writes_silence_and_stream_reset_clears_the_descriptor() {
        let mut r = Rig::new(Options::default());
        r.init();
        r.mem.write(BUF, &[0xaa; 640]).expect("guest ram");
        r.mem.write(BDL, &BUF.to_le_bytes()).expect("guest ram");
        r.mem.write(BDL + 8, &640u32.to_le_bytes()).expect("guest ram");
        r.mem.write(BDL + 12, &1u32.to_le_bytes()).expect("guest ram");
        let base = sd(0);
        r.w(base + SD_BDPL, 4, BDL as u32);
        r.w(base + SD_CBL, 4, 640);
        r.w(base + SD_LVI, 2, 0);
        // 16 kHz stereo S16 (48 kHz / 3), as API 29's HAL records: 640 bytes = 10 ms.
        r.w(base + SD_FMT, 2, 0x0211);
        r.w(base + SD_CTL, 4, 2 << 20 | 1 << 2 | SD_CTL_RUN);
        let reports = Reports::watch(&r.mem, &[]);
        assert_eq!(r.s.service(&r.mem, r.t0 + Duration::from_millis(10)), Some(r.t0 + Duration::from_millis(20)));
        reports.wrote(&[BUF]);
        let mut buf = [0xffu8; 640];
        r.mem.read(BUF, &mut buf).expect("guest ram");
        assert!(buf.iter().all(|&b| b == 0), "silence");
        assert_eq!(r.r(INTSTS, 4), INT_GIE | 1);
        // SRST: reads back set, the stream stops and its registers clear.
        r.w(base + SD_CTL, 1, SD_CTL_SRST);
        assert_eq!(r.r(base + SD_CTL, 1), SD_CTL_SRST);
        assert_eq!((r.r(base + SD_LPIB, 4), r.r(base + SD_CBL, 4), r.r(base + SD_STS, 1)), (0, 0, 0x20));
        assert!(!r.s.level());
        r.w(base + SD_CTL, 1, 0);
        assert_eq!(r.r(base + SD_CTL, 1), 0);
        assert_eq!(r.s.service(&r.mem, r.t0 + Duration::from_millis(30)), None);
    }

    #[test]
    fn an_empty_buffer_descriptor_stops_the_stream_with_a_descriptor_error() {
        let mut r = Rig::new(Options::default());
        r.init();
        // Entry 0: 0 bytes (all of RAM is zero).
        let base = sd(4);
        r.w(base + SD_BDPL, 4, BDL as u32);
        r.w(base + SD_CBL, 4, 960);
        r.w(base + SD_LVI, 2, 1);
        r.w(base + SD_FMT, 2, 0x0011);
        r.w(base + SD_CTL, 4, 1 << 20 | SD_CTL_RUN);
        assert_eq!(r.s.service(&r.mem, r.t0 + Duration::from_millis(1)), None, "nothing more to do: no spinning");
        assert_eq!(r.r(base + SD_STS, 1) & u32::from(SD_STS_DESE), u32::from(SD_STS_DESE));
        assert_eq!(r.r(INTSTS, 4), INT_GIE | 1 << 4);
        assert!(!r.s.streams[4].running);
    }

    /// Rings and lists a hostile guest puts at the top of the address space: every entry address
    /// that wraps is a bad address (no response, no transfer), never an overflow panic.
    #[test]
    fn ring_and_list_addresses_that_overflow_are_bad_addresses() {
        const TOP: u32 = 0xffff_ff80;
        let mut r = Rig::new(Options::default());
        r.init();
        // CORB at the top: its entries past 2^64 can't be read.
        r.w(CORBUBASE, 4, u32::MAX);
        r.w(CORBLBASE, 4, TOP);
        r.w(CORBWP, 2, 0xff);
        assert_eq!(r.r(RIRBWP, 2), 0, "nothing answered");
        // A good CORB again, the RIRB at the top: responses past 2^64 are dropped.
        r.w(CORBUBASE, 4, 0);
        r.w(CORBLBASE, 4, CORB as u32);
        r.w(CORBRP, 2, 0x8000);
        r.w(CORBRP, 2, 0);
        r.w(RIRBUBASE, 4, u32::MAX);
        r.w(RIRBLBASE, 4, TOP);
        let verbs = [verb(0, 0xf00, 0); 0xff];
        for (i, v) in verbs.iter().enumerate() {
            r.mem.write(CORB + (i as u64 + 1) * 4, &v.to_le_bytes()).expect("guest ram");
        }
        r.w(CORBWP, 2, 0xff);
        assert_eq!(r.r(CORBRP, 2), 0xff, "the CORB was consumed without a panic");
        // A list at the top: the stream makes no progress.
        let base = sd(4);
        r.w(base + SD_BDPU, 4, u32::MAX);
        r.w(base + SD_BDPL, 4, TOP);
        r.w(base + SD_CBL, 4, 960);
        r.w(base + SD_LVI, 2, 0xff);
        r.s.streams[4].entry = 0xff;
        r.w(base + SD_FMT, 2, 0x0011);
        r.w(base + SD_CTL, 4, 1 << 20 | SD_CTL_RUN);
        assert_eq!(r.s.service(&r.mem, r.t0 + Duration::from_millis(1)), None);
        // An entry whose own address fits but whose length and flags would be read past 2^64.
        r.w(base + SD_CTL, 4, 0);
        r.w(base + SD_BDPL, 4, 0xffff_fff8);
        r.s.streams[4].entry = 0;
        r.s.streams[4].cursor = None;
        r.w(base + SD_CTL, 4, 1 << 20 | SD_CTL_RUN);
        assert_eq!(r.s.service(&r.mem, r.t0 + Duration::from_millis(2)), None);
    }

    #[test]
    fn the_wall_clock_counts_at_24_mhz() {
        let r = Rig::new(Options::default());
        let mut b = [0u8; 4];
        r.s.read(WALCLK as u64, &mut b, r.t0 + Duration::from_millis(1));
        assert_eq!(u32::from_le_bytes(b), 24_000);
        r.s.read((ALIAS + WALCLK) as u64, &mut b, r.t0 + Duration::from_micros(10));
        assert_eq!(u32::from_le_bytes(b), 240, "and its alias");
    }

    #[test]
    fn more_than_two_channels_keep_the_first_two() {
        let f = StreamFormat { rate: 48_000, bits: 16, channels: 4 };
        let mut b = vec![1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8];
        assert_eq!(narrow(&mut b, f), [1, 1, 2, 2, 5, 5, 6, 6]);
    }
}
