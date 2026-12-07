//! Port I/O: the x86 board's second bus, beside the MMIO [`crate::bus::Bus`], and the guest time
//! its timers count.
//!
//! A port device sees the absolute port (not an offset), because the legacy devices answer on
//! scattered ports: the PIT on `0x40`–`0x43` and `0x61`, the PIC pair on `0x20` and `0xa0`, the
//! PM block on `0x600` and `0xcf9`. One `Arc` is inserted once per range it answers.
//!
//! A range also says which access widths it decodes. Two ranges may overlap when their widths
//! don't, as on the PC: `0xcf8` is the PCI configuration address for 4-byte accesses only, and a
//! byte at `0xcf9` is the reset control register.
use std::sync::Arc;
use std::time::Instant;

use crate::clock::GuestClock;

/// A port-mapped device. Accesses are 1, 2 or 4 bytes, little-endian; `port` is the first port
/// the access touches.
pub trait PioDevice: Send + Sync {
    fn read(&self, port: u16, data: &mut [u8]);
    fn write(&self, port: u16, data: &[u8]);
}

/// Which access widths a range decodes: a bit per byte count (`1 << len`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Widths(u8);

impl Widths {
    pub const ANY: Widths = Widths(1 << 1 | 1 << 2 | 1 << 4);
    pub const BYTE: Widths = Widths(1 << 1);
    pub const DWORD: Widths = Widths(1 << 4);

    fn has(self, len: usize) -> bool {
        len < 8 && self.0 & (1 << len) != 0
    }

    fn overlaps(self, other: Widths) -> bool {
        self.0 & other.0 != 0
    }
}

struct Range {
    base: u16,
    len: u16,
    widths: Widths,
    dev: Arc<dyn PioDevice>,
}

impl Range {
    fn contains(&self, port: u16) -> bool {
        port >= self.base && u32::from(port) < u32::from(self.base) + u32::from(self.len)
    }
}

/// Immutable after construction, so vCPU threads dispatch without locking.
#[derive(Default)]
pub struct PioBus {
    ranges: Vec<Range>,
}

impl PioBus {
    pub fn new() -> PioBus {
        PioBus::default()
    }

    /// Registers `dev` at `[base, base + len)` for every access width.
    pub fn insert(&mut self, base: u16, len: u16, dev: Arc<dyn PioDevice>) {
        self.insert_sized(base, len, Widths::ANY, dev);
    }

    /// Registers `dev` at `[base, base + len)` for the accesses `widths` names. Panics when it
    /// overlaps a range that decodes one of the same widths: the port map is static.
    pub fn insert_sized(&mut self, base: u16, len: u16, widths: Widths, dev: Arc<dyn PioDevice>) {
        let end = u32::from(base) + u32::from(len);
        assert!(len > 0 && end <= 0x1_0000, "port range {base:#x}+{len:#x} is empty or past 0xffff");
        assert!(
            self.ranges.iter().all(|r| {
                end <= u32::from(r.base) || u32::from(r.base) + u32::from(r.len) <= u32::from(base) || !r.widths.overlaps(widths)
            }),
            "port range {base:#x}+{len:#x} overlaps an existing device"
        );
        self.ranges.push(Range { base, len, widths, dev });
        self.ranges.sort_by_key(|r| r.base);
    }

    fn find(&self, port: u16, len: usize) -> Option<&Range> {
        self.ranges.iter().find(|r| r.contains(port) && r.widths.has(len))
    }

    /// Reads `data.len()` bytes at `port`. Returns false when nothing decodes the access, and
    /// fills `data` with `0xff` then, as an undriven ISA bus reads.
    pub fn read(&self, port: u16, data: &mut [u8]) -> bool {
        match self.find(port, data.len()) {
            Some(r) => {
                r.dev.read(port, data);
                true
            }
            None => {
                data.fill(0xff);
                false
            }
        }
    }

    /// Writes `data` at `port`. Returns false when nothing decodes the access (it is dropped).
    pub fn write(&self, port: u16, data: &[u8]) -> bool {
        match self.find(port, data.len()) {
            Some(r) => {
                r.dev.write(port, data);
                true
            }
            None => false,
        }
    }

    /// `(base, len)` of every range, in base order.
    pub fn regions(&self) -> impl Iterator<Item = (u16, u16)> + '_ {
        self.ranges.iter().map(|r| (r.base, r.len))
    }
}

/// The guest's time in nanoseconds since its board was built: what the PIT, the PM timer and
/// the CMOS RTC count. It stops while the guest clock is frozen and runs at its rate (#187), so
/// a timer the guest reads agrees with its other clocks.
pub trait GuestNanos: Send + Sync {
    fn now_ns(&self) -> u64;
}

/// Called after a guest write moved the time a timer's `poll` asks to be called at (the PIT's,
/// the RTC's), so the machine polls it again; never with the device's lock held.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// [`GuestNanos`] from the machine's [`GuestClock`]: host time since `origin`, moved by however
/// far the guest's clock leads the host's (steps, freezes and rates). Never goes backwards.
pub struct ClockNanos {
    origin: Instant,
    clock: Option<Arc<GuestClock>>,
    last: std::sync::atomic::AtomicU64,
}

impl ClockNanos {
    /// Host time since now, for a board with no guest clock to follow.
    pub fn host() -> ClockNanos {
        ClockNanos { origin: Instant::now(), clock: None, last: Default::default() }
    }

    /// Time since now, following `clock`.
    pub fn new(clock: Arc<GuestClock>) -> ClockNanos {
        ClockNanos { origin: Instant::now(), clock: Some(clock), last: Default::default() }
    }
}

impl GuestNanos for ClockNanos {
    fn now_ns(&self) -> u64 {
        let host = i64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(i64::MAX);
        let lead = self.clock.as_ref().map_or(0, |c| c.lead_ns());
        let now = u64::try_from(host.saturating_add(lead)).unwrap_or(0);
        // A clock change applied between our two reads could step back by a hair: hold the max.
        let prev = self.last.fetch_max(now, std::sync::atomic::Ordering::Relaxed);
        now.max(prev)
    }
}

/// A clock tests move by hand.
#[cfg(test)]
#[derive(Default)]
pub struct ManualNanos(pub std::sync::atomic::AtomicU64);

#[cfg(test)]
impl ManualNanos {
    pub fn advance(&self, ns: u64) {
        self.0.fetch_add(ns, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
impl GuestNanos for ManualNanos {
    fn now_ns(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Converts `ticks` of a `hz` counter into nanoseconds, rounding up (a deadline is never early).
pub(crate) fn ticks_to_ns(ticks: u64, hz: u64) -> u64 {
    let ns = (u128::from(ticks) * 1_000_000_000).div_ceil(u128::from(hz));
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// How many whole ticks of a `hz` counter fit in `ns`.
pub(crate) fn ns_to_ticks(ns: u64, hz: u64) -> u64 {
    u64::try_from(u128::from(ns) * u128::from(hz) / 1_000_000_000).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Log(Mutex<Vec<(u16, usize, u64)>>);
    impl PioDevice for Log {
        fn read(&self, port: u16, data: &mut [u8]) {
            data.fill(port as u8);
        }
        fn write(&self, port: u16, data: &[u8]) {
            self.0.lock().expect("lock").push((port, data.len(), crate::bus::le_value(data)));
        }
    }

    #[test]
    fn dispatches_by_range_and_reads_ff_where_nothing_is() {
        let a = Arc::new(Log::default());
        let b = Arc::new(Log::default());
        let mut bus = PioBus::new();
        bus.insert(0x40, 4, a.clone());
        bus.insert(0x61, 1, a.clone());
        bus.insert(0x3f8, 8, b.clone());
        assert!(bus.write(0x43, &[0xb0]));
        assert!(bus.write(0x61, &[1]));
        assert!(bus.write(0x3fd, &[7]));
        assert!(!bus.write(0x44, &[0]));
        let mut d = [0u8; 1];
        assert!(bus.read(0x42, &mut d));
        assert_eq!(d, [0x42]);
        assert!(!bus.read(0x3f7, &mut d));
        assert_eq!(d, [0xff]);
        assert_eq!(*a.0.lock().expect("lock"), [(0x43, 1, 0xb0), (0x61, 1, 1)]);
        assert_eq!(*b.0.lock().expect("lock"), [(0x3fd, 1, 7)]);
        assert_eq!(bus.regions().collect::<Vec<_>>(), [(0x40, 4), (0x61, 1), (0x3f8, 8)]);
    }

    #[test]
    fn a_byte_at_cf9_is_reset_and_a_dword_at_cf8_is_pci() {
        let pci = Arc::new(Log::default());
        let reset = Arc::new(Log::default());
        let mut bus = PioBus::new();
        bus.insert_sized(0xcf8, 4, Widths::DWORD, pci.clone());
        bus.insert_sized(0xcf9, 1, Widths::BYTE, reset.clone());
        assert!(bus.write(0xcf8, &0x8000_0000u32.to_le_bytes()));
        assert!(bus.write(0xcf9, &[0x06]));
        // The kernel's type-1 probe writes a byte to 0xcfb: nothing decodes it.
        assert!(!bus.write(0xcfb, &[1]));
        assert_eq!(*pci.0.lock().expect("lock"), [(0xcf8, 4, 0x8000_0000)]);
        assert_eq!(*reset.0.lock().expect("lock"), [(0xcf9, 1, 6)]);
    }

    #[test]
    #[should_panic(expected = "overlaps")]
    fn overlapping_ranges_of_the_same_width_panic() {
        let mut bus = PioBus::new();
        bus.insert(0x20, 2, Arc::new(Log::default()));
        bus.insert(0x21, 1, Arc::new(Log::default()));
    }

    #[test]
    fn the_guest_clock_time_never_goes_back() {
        let clock = Arc::new(GuestClock::new());
        let t = ClockNanos::new(clock);
        let a = t.now_ns();
        assert!(t.now_ns() >= a);
        assert!(ClockNanos::host().now_ns() < 1_000_000_000);
    }

    #[test]
    fn tick_conversions_round_the_right_way() {
        assert_eq!(ns_to_ticks(1_000_000_000, 1_193_182), 1_193_182);
        assert_eq!(ticks_to_ns(1, 1_193_182), 839);
        assert_eq!(ns_to_ticks(838, 1_193_182), 0);
        assert_eq!(ns_to_ticks(ticks_to_ns(12345, 3_579_545), 3_579_545), 12345);
    }
}
