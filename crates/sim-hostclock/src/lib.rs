//! The host's raw monotonic clock as an integer, for the recording clock (`sim_core::clock`).
//!
//! `Instant` is opaque across processes and emu is a separate process, so the recorder reads
//! this instead. Its own crate so `sim-core` stays free of FFI and the front ends read the clock
//! without linking the hypervisor crate; the callers hand [`mono_ns`] to `sim_core::clock`.
//! [`mach_timebase`] converts mach ticks to nanoseconds, and [`continuous_offset_ns`] moves a
//! stamp on the continuous clock (a log's `machTimestamp`, which counts the host's sleep) onto
//! [`mono_ns`]'s.

/// The host's monotonic clock in nanoseconds, comparable across processes on this boot.
///
/// - macOS: `CLOCK_UPTIME_RAW` (`mach_absolute_time`, which stops while the host sleeps). Not
///   `CLOCK_MONOTONIC`, which keeps running in sleep. rustix has no binding for it on Darwin.
/// - Other unix: `CLOCK_MONOTONIC`.
/// - Windows: nanoseconds since the first call in this process, so not comparable across
///   processes.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn mono_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a live, writable `timespec` for the call, and `CLOCK_UPTIME_RAW` is a valid
    // clock id on every macOS this builds for (10.12 and later), so the call cannot fail.
    unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn mono_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(not(unix))]
pub fn mono_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    let start = *START.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// How long the calling thread has run, in nanoseconds; 0 on Windows.
///
/// macOS has it from libc too: rustix's `clock_gettime` there would be this crate's only use of rustix.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a live, writable `timespec` for the call, and `CLOCK_THREAD_CPUTIME_ID` is a valid clock id on
    // every macOS this builds for (10.12 and later), so the call cannot fail.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn thread_cpu_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(not(unix))]
pub fn thread_cpu_ns() -> u64 {
    0
}

/// The host's mach timebase as `(numer, denom)`: mach absolute time ticks times `numer / denom`
/// are nanoseconds of [`mono_ns`]'s clock (125/3 on Apple silicon, 1/1 on Intel Macs). Logs that
/// stamp events in mach ticks (`log stream`'s `machTimestamp`) are joined to that clock with it.
///
/// Other hosts have no mach time: `(1, 1)`, so ticks are taken for nanoseconds.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn mach_timebase() -> (u32, u32) {
    #[repr(C)]
    struct Info {
        numer: u32,
        denom: u32,
    }
    // libc's binding is deprecated in favor of the mach2 crate; one declaration here is less.
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Info) -> libc::c_int;
    }
    let mut info = Info { numer: 0, denom: 0 };
    // SAFETY: `info` is a live, writable struct laid out as `mach_timebase_info_data_t` (two
    // `uint32_t`s, `#[repr(C)]`), and the call only writes those two fields.
    let status = unsafe { mach_timebase_info(&mut info) };
    if status != 0 || info.denom == 0 { (1, 1) } else { (info.numer, info.denom) }
}

#[cfg(not(target_os = "macos"))]
pub fn mach_timebase() -> (u32, u32) {
    (1, 1)
}

/// The host's continuous clock in nanoseconds: [`mono_ns`]'s count plus the time the host has
/// slept since boot.
///
/// - macOS: `CLOCK_MONOTONIC_RAW` (`mach_continuous_time` in nanoseconds), the clock `log`
///   stamps `machTimestamp` with: on a host that has slept, a stream's stamps match it, not
///   `CLOCK_UPTIME_RAW`.
/// - Elsewhere: [`mono_ns`], so [`continuous_offset_ns`] is 0.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn mach_continuous_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a live, writable `timespec` for the call, and `CLOCK_MONOTONIC_RAW` is a
    // valid clock id on every macOS this builds for (10.12 and later), so the call cannot fail.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut ts) };
    (ts.tv_sec as u64) * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(not(target_os = "macos"))]
pub fn mach_continuous_ns() -> u64 {
    mono_ns()
}

/// How far the continuous clock ([`mach_continuous_ns`]) is ahead of [`mono_ns`]'s, in
/// nanoseconds: the time the host has slept since boot. Subtracting it from a continuous stamp
/// gives the uptime clock's. The two are read back to back, the uptime clock on either side of
/// the continuous one, so the error is half a read (well under a microsecond); the offset only
/// changes when the host sleeps.
pub fn continuous_offset_ns() -> u64 {
    // Off macOS both clocks are the same, so the offset is exactly 0 (reading them back to back
    // would leave a tick of noise).
    if cfg!(not(target_os = "macos")) {
        return 0;
    }
    let before = mono_ns();
    let continuous = mach_continuous_ns();
    let after = mono_ns();
    continuous.saturating_sub(before + after.saturating_sub(before) / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_ns_never_goes_back() {
        let mut last = mono_ns();
        assert!(last > 0 || cfg!(not(unix)));
        for _ in 0..1000 {
            let now = mono_ns();
            assert!(now >= last);
            last = now;
        }
    }

    #[test]
    fn a_thread_that_sleeps_does_not_run() {
        let (wall, cpu) = (mono_ns(), thread_cpu_ns());
        std::thread::sleep(std::time::Duration::from_millis(30));
        let (wall, cpu) = (mono_ns() - wall, thread_cpu_ns() - cpu);
        assert!(cpu < wall, "ran {cpu} ns of {wall}");
        assert!(thread_cpu_ns() > 0 || cfg!(not(unix)));
    }

    #[test]
    fn the_timebase_is_a_ratio_and_known_on_this_host() {
        let (numer, denom) = mach_timebase();
        assert!(numer > 0 && denom > 0);
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert_eq!((numer, denom), (125, 3));
        } else if cfg!(not(target_os = "macos")) {
            assert_eq!((numer, denom), (1, 1));
        }
    }

    #[test]
    fn the_continuous_clock_is_ahead_by_a_steady_offset() {
        let offset = continuous_offset_ns();
        let (a, c) = (mono_ns(), mach_continuous_ns());
        // The continuous clock never trails the uptime one (it counts sleep on top), and the
        // offset holds while the host is awake: a later reading agrees to well under a second.
        assert!(c + 1_000_000 >= a + offset && c <= a + offset + 1_000_000, "{a} {c} {offset}");
        if cfg!(not(target_os = "macos")) {
            assert_eq!(offset, 0);
        }
        assert!(continuous_offset_ns().abs_diff(offset) < 1_000_000);
    }

    #[test]
    fn mono_ns_advances_with_real_time() {
        let a = mono_ns();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(mono_ns() - a >= 20_000_000);
    }
}
