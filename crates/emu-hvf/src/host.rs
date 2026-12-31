//! Host thread and process operations that std and rustix don't wrap. Hole punching lives in
//! `emu-sparse`.

/// Hands `file`'s writes to the drive, in order with later ones: what a guest's disk flush promises.
/// macOS' plain fsync leaves the drive free to write them in any order, which a power cut shows;
/// `F_BARRIERFSYNC` doesn't, and costs far less than emptying the drive's cache (`F_FULLFSYNC`,
/// std's `sync_all`; #3273 measured both). A volume without barriers gets the plain one.
pub fn ordered_sync(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is this open file's, and the command takes no argument.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } != -1 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL | libc::ENOTTY)) {
            return Err(e);
        }
    }
    #[cfg(unix)]
    return rustix::fs::fsync(file).map_err(std::io::Error::from);
    #[cfg(not(unix))]
    return file.sync_data();
}

/// Which start of the host this is: the same until the host restarts, `None` where it can't be told.
/// What a program wrote before that is still in the host's memory, on the drive or not.
pub fn host_boot() -> Option<String> {
    #[cfg(target_os = "linux")]
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    #[cfg(target_os = "macos")]
    let id = {
        let mut buf = [0u8; 64];
        let mut len = buf.len();
        // SAFETY: a NUL-terminated name; `buf` is `len` writable bytes and `len` is updated to the
        // bytes written; no new value is set.
        let rc =
            unsafe { libc::sysctlbyname(c"kern.bootsessionuuid".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
        if rc != 0 {
            return None;
        }
        std::str::from_utf8(buf.get(..len)?).ok()?.trim_end_matches('\0').to_string()
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let id = String::new();
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// Gives the host the memory this process freed but its allocator still holds, and returns how much
/// went back in bytes. glibc keeps a heap per thread, so what many threads freed at once (a guest's
/// renderer contexts at a reboot) otherwise stays resident; 0 with any other allocator, which this
/// leaves alone.
pub fn trim_heap() -> u64 {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let resident = || -> Option<u64> { std::fs::read_to_string("/proc/self/statm").ok()?.split(' ').nth(1)?.parse().ok() };
        let before = resident();
        // SAFETY: takes no pointer; it locks each heap in turn, as an allocation does.
        unsafe { libc::malloc_trim(0) };
        let pages = before.zip(resident()).map_or(0, |(b, a)| b.saturating_sub(a));
        pages * rustix::param::page_size() as u64
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    0
}

/// [`trim_heap`] on a thread of its own, `after` from now, for a boot that just completed: the
/// threads that started the guest's renderer contexts have freed up to 60 MiB that their heaps
/// keep resident, at some boots and not at others (#6433). With `verbose`, says how much went back.
/// The thread's result is that, in bytes.
pub fn trim_heap_later(after: std::time::Duration, verbose: bool) -> std::io::Result<std::thread::JoinHandle<u64>> {
    std::thread::Builder::new().name("trim-heap".into()).spawn(move || {
        std::thread::sleep(after);
        let t = std::time::Instant::now();
        let bytes = trim_heap();
        if verbose && bytes > 0 {
            eprintln!("emu: boot: {} MiB of freed memory given back to the host in {} ms", bytes >> 20, t.elapsed().as_millis());
        }
        bytes
    })
}

/// Heaps glibc may spread this process's threads over. Its default is 8 for each CPU.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const HEAPS: libc::c_int = 8;

/// Has glibc share 8 heaps between this process's threads, before it starts any. emu and its
/// renderer run over a hundred threads, new ones each boot, and what one frees stays resident in
/// its heap between what others still use: with the default 32 heaps of a 4 CPU host, emu grew 2 to
/// 4 MiB at each reboot with nothing leaked, and not at all with 8. `MALLOC_ARENA_MAX` and a
/// `GLIBC_TUNABLES` that names it still decide. Does nothing with any other allocator.
pub fn share_heaps() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let chosen = std::env::var_os("MALLOC_ARENA_MAX").is_some()
            || std::env::var("GLIBC_TUNABLES").is_ok_and(|t| t.contains("glibc.malloc.arena_max"));
        if !chosen {
            // SAFETY: takes no pointer; it sets a limit the allocator reads when a thread needs a heap.
            unsafe { libc::mallopt(libc::M_ARENA_MAX, HEAPS) };
        }
    }
}

/// A macOS quality-of-service class for a thread. The scheduler places and clocks threads by it:
/// a process launched from a background-clamped parent (a CI agent, a daemon) otherwise runs
/// every thread at that parent's QoS, which keeps it on efficiency cores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qos {
    UserInteractive,
    /// Work something waits on: vCPUs and the device workers they start.
    UserInitiated,
    /// Housekeeping no guest or client waits on.
    Utility,
    /// Never for anything a device waits on: it may not run for long stretches.
    Background,
}

#[cfg(target_os = "macos")]
impl Qos {
    fn class(self) -> libc::qos_class_t {
        match self {
            Qos::UserInteractive => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
            Qos::UserInitiated => libc::qos_class_t::QOS_CLASS_USER_INITIATED,
            Qos::Utility => libc::qos_class_t::QOS_CLASS_UTILITY,
            Qos::Background => libc::qos_class_t::QOS_CLASS_BACKGROUND,
        }
    }
}

/// Sets the calling thread's QoS class. A no-op off macOS.
///
/// It is not inherited: a thread created afterwards with `std::thread::spawn` starts at
/// `QOS_CLASS_DEFAULT` (`sys/qos.h`: "the default QOS class for threads created by
/// pthread_create() without an attribute specifying a QOS class"; libpthread's
/// `_pthread_attr_default.qosclass` is `THREAD_QOS_LEGACY`), so each thread that matters sets its
/// own. The class is a request: the task's role can cap it (a process with no application role
/// gets `USER_INTERACTIVE` and `USER_INITIATED` squashed to LEGACY, a daemon's `USER_INTERACTIVE`
/// to `USER_INITIATED`, `task_policy.c`), and [`qos`] reads the request back, not what ran.
/// docs/research/frame-path-qos.md.
pub fn set_qos(qos: Qos) {
    SET_HERE.with(|c| c.set(Some(qos)));
    apply_qos(qos);
}

fn apply_qos(qos: Qos) {
    let qos = qos.in_profile(farm_profile());
    #[cfg(target_os = "macos")]
    {
        // SAFETY: plain value arguments; affects only the calling thread's scheduling.
        let _ = unsafe { libc::pthread_set_qos_class_self_np(qos.class(), 0) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = qos;
}

impl Qos {
    /// The class this one runs at under a profile: itself, or one class lower in the farm
    /// profile ([`set_farm_profile`]): UserInteractive to UserInitiated, UserInitiated to Utility.
    /// Utility and Background stay, so housekeeping never drops to Background, which may not run
    /// for long stretches.
    pub fn in_profile(self, farm: bool) -> Qos {
        match (farm, self) {
            (true, Qos::UserInteractive) => Qos::UserInitiated,
            (true, Qos::UserInitiated) => Qos::Utility,
            (_, q) => q,
        }
    }
}

/// Whether [`set_farm_profile`] was called.
static FARM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs every class this process sets from now on one class lower ([`Qos::in_profile`]): vCPUs
/// and the frame path at UserInitiated instead of UserInteractive, device workers and the
/// renderer's threads at Utility instead of UserInitiated (#2721). For a farm of headless devices,
/// where 4N vCPU threads in the top class compete with each other and with the host. Call it
/// before any thread starts; a thread classed earlier keeps its class. The threads
/// [`class_new_threads`] classes follow it too. The vCPUs lose the top class's timer latency tier
/// 0 with it (UserInitiated's is 1, docs/research/frame-path-qos.md 2.1), which fires an idle
/// guest's timer on time (#1619): the farm A/B decides whether that costs a headless device.
pub fn set_farm_profile() {
    FARM.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the farm profile ([`set_farm_profile`]) is on.
pub fn farm_profile() -> bool {
    FARM.load(std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    /// The class [`set_qos`] or [`set_qos_once`] gave this thread, if either did.
    static SET_HERE: std::cell::Cell<Option<Qos>> = const { std::cell::Cell::new(None) };
}

/// Readies the calling thread for work a frame waits on: `USER_INTERACTIVE` ([`set_qos`]), so it
/// runs ahead of the default-class threads of a busy host, and its wakeups come on time: the
/// class brings timer latency tier 0 with it (`thread_policy.c`'s `qos_latency_qos` table maps
/// `THREAD_QOS_USER_INTERACTIVE` to `LATENCY_QOS_TIER_0`), the tier [`set_timer_latency_tier0`]
/// sets on an unclassed thread. Never both: the tier's policy removes the class, and then the
/// class is refused ([`set_timer_latency_tier0`]). For `display-frames`, `post-ticker`, the
/// vCPUs and the desktop's frame reader (docs/research/frame-path-qos.md). A no-op off macOS. The
/// class cut the guest's missed frames under load on a Mac, the tier fixed vsync wakeups (#1619),
/// each measured on its own.
pub fn set_frame_thread() {
    set_qos(Qos::UserInteractive);
}

/// [`set_qos`] for a callback that runs on a thread this process didn't create (a native
/// library's worker calling back into us): the first call on a thread sets its class, later ones
/// cost a thread-local read, and a thread [`set_qos`] already classed keeps its class. Returns
/// whether this call set it. It reaches only threads that call us; a library thread that never
/// does keeps `QOS_CLASS_DEFAULT`, and `thread_policy_set(THREAD_QOS_POLICY)` on another thread is
/// refused outside developer boots (`thread_policy.c`: `allow_qos_policy_set`).
pub fn set_qos_once(qos: Qos) -> bool {
    SET_HERE.with(|slot| set_once(slot, qos, apply_qos))
}

fn set_once(slot: &std::cell::Cell<Option<Qos>>, qos: Qos, apply: impl FnOnce(Qos)) -> bool {
    if slot.get().is_some() {
        return false;
    }
    slot.set(Some(qos));
    apply(qos);
    true
}

/// The class a new thread is given at its start: `wanted`, only when it has none yet (`current`
/// is `None`, the default class). A thread created with a class (a dispatch worker, a `pthread_attr`
/// QoS) keeps it.
#[cfg(any(target_os = "macos", test))]
fn start_class(current: Option<Qos>, wanted: Option<Qos>) -> Option<Qos> {
    if current.is_some() { None } else { wanted }
}

#[cfg(any(target_os = "macos", test))]
fn qos_code(qos: Qos) -> u8 {
    match qos {
        Qos::UserInteractive => 1,
        Qos::UserInitiated => 2,
        Qos::Utility => 3,
        Qos::Background => 4,
    }
}

#[cfg(any(target_os = "macos", test))]
fn qos_from_code(code: u8) -> Option<Qos> {
    [Qos::UserInteractive, Qos::UserInitiated, Qos::Utility, Qos::Background].into_iter().find(|q| qos_code(*q) == code)
}

/// The class [`class_new_threads`] gives (a [`qos_code`]); 0: none.
#[cfg(target_os = "macos")]
static NEW_THREAD_CLASS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The introspection hook installed before ours, called after it.
#[cfg(target_os = "macos")]
static PREVIOUS_HOOK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(target_os = "macos")]
static HOOK_INSTALLED: std::sync::Once = std::sync::Once::new();

#[cfg(target_os = "macos")]
type IntrospectionHook = unsafe extern "C" fn(event: libc::c_uint, thread: libc::pthread_t, addr: *mut libc::c_void, size: libc::size_t);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// `<pthread/introspection.h>`: the hook runs on thread creation, start, end and teardown.
    fn pthread_introspection_hook_install(hook: Option<IntrospectionHook>) -> Option<IntrospectionHook>;
}

/// `PTHREAD_INTROSPECTION_THREAD_START`: called on the new thread itself, before its start routine.
#[cfg(target_os = "macos")]
const PTHREAD_INTROSPECTION_THREAD_START: libc::c_uint = 2;

#[cfg(target_os = "macos")]
unsafe extern "C" fn class_on_start(event: libc::c_uint, thread: libc::pthread_t, addr: *mut libc::c_void, size: libc::size_t) {
    if event == PTHREAD_INTROSPECTION_THREAD_START {
        let wanted = qos_from_code(NEW_THREAD_CLASS.load(std::sync::atomic::Ordering::Relaxed));
        if let Some(q) = start_class(qos(), wanted) {
            // A self call: it classes only the thread starting now. Not `set_qos`: `SET_HERE`
            // stays empty, so `set_qos_once` (the fence callback) can still raise this thread.
            apply_qos(q);
        }
    }
    let previous = PREVIOUS_HOOK.load(std::sync::atomic::Ordering::Acquire);
    if previous != 0 {
        // SAFETY: `previous` is the non-null hook `pthread_introspection_hook_install` returned,
        // stored once just after the install (a thread starting in between reads 0 and skips
        // the chain); it takes the arguments the library gave us.
        unsafe {
            let previous: IntrospectionHook = std::mem::transmute::<usize, IntrospectionHook>(previous);
            previous(event, thread, addr, size);
        }
    }
}

/// Gives every thread started from now on with no class of its own `qos`, as the thread's first
/// act (a pthread introspection hook at `THREAD_START`, so the call is the thread classing
/// itself, which needs no privilege). For the GPU renderer's threads, which emu doesn't create and
/// which never call back into it (#1645): they otherwise run at the default class, priority 31,
/// below a host compile's threads. emu's own threads set their class after starting and keep it;
/// a thread created with a class keeps it. Call it before the renderer starts threads; a later
/// call changes the class for threads started after it. Returns whether the hook is in place;
/// always false off macOS.
pub fn class_new_threads(qos: Qos) -> bool {
    #[cfg(target_os = "macos")]
    {
        NEW_THREAD_CLASS.store(qos_code(qos), std::sync::atomic::Ordering::Relaxed);
        HOOK_INSTALLED.call_once(|| {
            // SAFETY: installs a hook with the signature `<pthread/introspection.h>` names; the
            // hook touches only atomics and the starting thread's own QoS. The previous hook is
            // chained so a profiler's keeps working; a thread starting before it is stored only
            // misses that hook's start event.
            let previous = unsafe { pthread_introspection_hook_install(Some(class_on_start)) };
            PREVIOUS_HOOK.store(previous.map_or(0, |f| f as usize), std::sync::atomic::Ordering::Release);
        });
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = qos;
        false
    }
}

/// What xnu validates a real-time request against (`osfmk/kern/sched_rt.c`,
/// `sched_realtime_timebase_init`): the smallest computation, 50 us.
pub const REALTIME_MIN_COMPUTATION_NS: u64 = 50_000;
/// The largest computation, 50 ms.
pub const REALTIME_MAX_COMPUTATION_NS: u64 = 50_000_000;

/// A Mach time-constraint (real-time) policy for the calling thread, in nanoseconds: the thread
/// wakes every `period_ns`, needs `computation_ns` of CPU, and has to have had it by
/// `constraint_ns` after waking (`mach/thread_policy.h`, `thread_time_constraint_policy`).
/// Real-time threads run above every timeshare one (priority 97 and up, QoS classes top out
/// at 46), so it is for the one or two threads that must hit each frame, with a small computation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Realtime {
    period_ns: u64,
    computation_ns: u64,
    constraint_ns: u64,
}

/// Why a [`Realtime`] was refused or didn't apply.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RealtimeError {
    #[error("computation {0} ns is outside {REALTIME_MIN_COMPUTATION_NS}..={REALTIME_MAX_COMPUTATION_NS} ns, which the kernel refuses")]
    Computation(u64),
    #[error("constraint {constraint} ns is below computation {computation} ns")]
    Constraint { computation: u64, constraint: u64 },
    #[error("constraint {constraint} ns is past the period {period} ns")]
    Period { period: u64, constraint: u64 },
    #[error("a time doesn't fit the kernel's 32-bit absolute-time field")]
    Overflow,
    #[error("thread_policy_set failed: kern_return {0}")]
    Kernel(i32),
}

impl Realtime {
    /// Checks what the kernel does (`thread_policy.c`: constraint >= computation, computation
    /// within the bounds above) and that the constraint fits the period (0: aperiodic).
    pub fn new(period_ns: u64, computation_ns: u64, constraint_ns: u64) -> Result<Realtime, RealtimeError> {
        if !(REALTIME_MIN_COMPUTATION_NS..=REALTIME_MAX_COMPUTATION_NS).contains(&computation_ns) {
            return Err(RealtimeError::Computation(computation_ns));
        }
        if constraint_ns < computation_ns {
            return Err(RealtimeError::Constraint { computation: computation_ns, constraint: constraint_ns });
        }
        if period_ns != 0 && constraint_ns > period_ns {
            return Err(RealtimeError::Period { period: period_ns, constraint: constraint_ns });
        }
        Ok(Realtime { period_ns, computation_ns, constraint_ns })
    }

    pub fn period_ns(self) -> u64 {
        self.period_ns
    }

    pub fn constraint_ns(self) -> u64 {
        self.constraint_ns
    }

    /// The computation the kernel keeps: below half the constraint it is raised to half
    /// ("to avoid unintended preemption and associated timer interrupts"), at most the maximum.
    pub fn computation_ns(self) -> u64 {
        self.computation_ns.max(self.constraint_ns / 2).min(REALTIME_MAX_COMPUTATION_NS)
    }

    /// `[period, computation, constraint]` in mach absolute-time units for a timebase of
    /// `numer/denom` ns per unit (`mach_timebase_info`: 125/3 on Apple silicon, 1/1 on Intel).
    #[cfg(any(target_os = "macos", test))]
    fn absolute(self, numer: u32, denom: u32) -> Result<[u32; 3], RealtimeError> {
        let conv = |ns: u64| {
            let abs = u128::from(ns) * u128::from(denom) / u128::from(numer.max(1));
            u32::try_from(abs).map_err(|_| RealtimeError::Overflow)
        };
        Ok([conv(self.period_ns)?, conv(self.computation_ns)?, conv(self.constraint_ns)?])
    }

    /// The inverse of [`Realtime::absolute`], for reading a policy back.
    #[cfg(any(target_os = "macos", test))]
    fn from_absolute(abs: [u32; 3], numer: u32, denom: u32) -> Realtime {
        let conv = |a: u32| u64::from(a) * u64::from(numer) / u64::from(denom.max(1));
        Realtime { period_ns: conv(abs[0]), computation_ns: conv(abs[1]), constraint_ns: conv(abs[2]) }
    }
}

/// Makes the calling thread real-time with `policy`. `Ok(false)` off macOS (nothing applied).
///
/// The thread must block between arrivals: a real-time thread that computes for
/// `max_unsafe_rt_quanta` (100) quanta without blocking is demoted by the scheduler's fail-safe
/// (`sched_prim.c`), and its quantum is capped at that budget (`thread_quantum_init`). The
/// scheduler orders real-time threads by deadline (`wake time + constraint`), and a
/// computation or constraint larger than needed makes the thread look like a bigger reservation to
/// every other real-time thread on the host. Like the latency tier it drops the thread's QoS class
/// (see [`set_timer_latency_tier0`]); the thread is real-time without one. Not undone by [`set_qos`]: the thread stays real-time
/// until it exits, or asks for `THREAD_STANDARD_POLICY`.
pub fn set_realtime(policy: Realtime) -> Result<bool, RealtimeError> {
    #[cfg(target_os = "macos")]
    {
        let (numer, denom) = timebase();
        let [period, computation, constraint] = policy.absolute(numer, denom)?;
        let mut info = libc::thread_time_constraint_policy { period, computation, constraint, preemptible: 1 };
        // SAFETY: `pthread_mach_thread_np(pthread_self())` names the calling thread; the policy
        // pointer references a live local of THREAD_TIME_CONSTRAINT_POLICY_COUNT integers.
        let rc = unsafe {
            libc::thread_policy_set(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                (&raw mut info).cast(),
                libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            )
        };
        if rc != 0 {
            return Err(RealtimeError::Kernel(rc));
        }
        Ok(true)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = policy;
        Ok(false)
    }
}

/// The calling thread's real-time policy as the kernel holds it (its computation as the kernel
/// kept it, see [`Realtime::computation_ns`]); `None` when the thread isn't real-time, and off
/// macOS.
pub fn realtime() -> Option<Realtime> {
    #[cfg(target_os = "macos")]
    {
        let (numer, denom) = timebase();
        let mut info = libc::thread_time_constraint_policy { period: 0, computation: 0, constraint: 0, preemptible: 0 };
        let mut count = libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT;
        let mut default: libc::boolean_t = 0;
        // SAFETY: as `set_realtime`; `count` and `default` are live locals the call writes.
        let rc = unsafe {
            libc::thread_policy_get(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                (&raw mut info).cast(),
                &mut count,
                &mut default,
            )
        };
        // `default`: the thread has no such policy, and `info` holds the defaults.
        (rc == 0 && default == 0).then(|| Realtime::from_absolute([info.period, info.computation, info.constraint], numer, denom))
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Nanoseconds per mach absolute-time unit, as `(numer, denom)`. libc marks `mach_timebase_info`
/// deprecated in favor of the `mach2` crate; one call isn't worth a dependency.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn timebase() -> (u32, u32) {
    let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the out-pointer references a live local.
    let rc = unsafe { libc::mach_timebase_info(&mut info) };
    if rc != 0 || info.numer == 0 || info.denom == 0 { (1, 1) } else { (info.numer, info.denom) }
}

/// Asks the kernel to fire the calling thread's timers within about 1 ms of their deadline
/// (latency QoS tier 0) instead of coalescing them. A no-op off macOS.
///
/// macOS lets a timed wait fire late by a fraction of its length: a QoS-class thread gets latency
/// tier 1, whose leeway is a quarter of the wait up to 5 ms (`kern.timer_coalesce_tier1_*`), so a
/// 16.7 ms wait fires 0-4.2 ms late. Hypervisor.framework sleeps an idle vCPU inside
/// `hv_vcpu_run` until the guest's timer deadline on the vCPU's own thread, so that leeway delays
/// every guest timer interrupt, the guest composer's vsync included (#1619). Tier 0's leeway is an
/// eighth of the wait up to 1 ms. Measured on this host with 16.7 ms waits: tier 1 mean 2.2 ms
/// late, max 4.2; tier 0 mean 0.9, max 1.0.
///
/// It opts the thread out of QoS classes, in either order: a legacy `thread_policy_set` removes
/// the thread's class (`thread_policy.c`: "Threads without static_param set reset their QoS when
/// other policies are applied"), and a thread without one can't take one again
/// (`pthread_workqueue.c`'s `bsdthread_set_self`: "Threads opted out of QoS can't change QoS",
/// `EPERM`), so [`qos`] reads `None` either way, as macOS CI showed. For a classed thread use the
/// class's own tier instead ([`set_frame_thread`]). [`set_realtime`] removes the class too.
pub fn set_timer_latency_tier0() {
    #[cfg(target_os = "macos")]
    {
        // LATENCY_QOS_TIER_0 from <mach/thread_policy.h>: (0xFF << 16) | 1.
        let mut policy = libc::thread_latency_qos_policy { thread_latency_qos_tier: (0xFF << 16) | 1 };
        // SAFETY: `pthread_mach_thread_np(pthread_self())` names the calling thread without taking
        // a port reference; the policy pointer references a live local whose size is
        // THREAD_LATENCY_QOS_POLICY_COUNT integers. It affects only this thread's timer leeway.
        let _ = unsafe {
            libc::thread_policy_set(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_LATENCY_QOS_POLICY as libc::thread_policy_flavor_t,
                (&raw mut policy).cast(),
                libc::THREAD_LATENCY_QOS_POLICY_COUNT,
            )
        };
    }
}

/// `TASK_FOREGROUND_APPLICATION` from `<mach/task_policy.h>`, the task role that lets a
/// UserInteractive class hold.
#[cfg(target_os = "macos")]
const TASK_FOREGROUND_APPLICATION: libc::c_int = 1;
#[cfg(target_os = "macos")]
const TASK_CATEGORY_POLICY: libc::c_uint = 1;

#[cfg(target_os = "macos")]
#[repr(C)]
struct TaskCategoryPolicy {
    role: libc::c_int,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
    fn task_policy_set(task: libc::mach_port_t, flavor: libc::c_uint, info: *mut libc::c_int, count: libc::c_uint) -> libc::c_int;
    fn task_policy_get(
        task: libc::mach_port_t,
        flavor: libc::c_uint,
        info: *mut libc::c_int,
        count: *mut libc::c_uint,
        get_default: *mut libc::c_int,
    ) -> libc::c_int;
}

/// Gives this process the foreground application role (`task_policy_set` with
/// `TASK_CATEGORY_POLICY`), unprivileged. Without a role (a process started from a shell), the
/// kernel flattens UserInteractive and UserInitiated requests to the default priority (31); with
/// it UserInteractive holds at 47 and UserInitiated at 37 (#1641). Call it before starting
/// threads. Returns whether the kernel accepted it; always false off macOS.
pub fn set_foreground_role() -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut policy = TaskCategoryPolicy { role: TASK_FOREGROUND_APPLICATION };
        // SAFETY: `mach_task_self_` is this task's own port, set once at process start; the info pointer references a live
        // local of one integer, the size TASK_CATEGORY_POLICY's count of 1 names.
        let rc = unsafe { task_policy_set(mach_task_self_, TASK_CATEGORY_POLICY, (&raw mut policy).cast(), 1) };
        rc == 0
    }
    #[cfg(not(target_os = "macos"))]
    false
}

/// Whether this process has the foreground application role; `None` if the kernel won't say, and
/// always `None` off macOS.
pub fn foreground_role() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let mut policy = TaskCategoryPolicy { role: 0 };
        let mut count: libc::c_uint = 1;
        let mut default: libc::c_int = 0;
        // SAFETY: the task is this process's own port; every pointer references a live local, and
        // `count` is the one integer TASK_CATEGORY_POLICY returns.
        let rc = unsafe { task_policy_get(mach_task_self_, TASK_CATEGORY_POLICY, (&raw mut policy).cast(), &mut count, &mut default) };
        (rc == 0).then_some(policy.role == TASK_FOREGROUND_APPLICATION)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// The calling thread's requested QoS class; `None` for `QOS_CLASS_DEFAULT`, unspecified, or off
/// macOS.
pub fn qos() -> Option<Qos> {
    #[cfg(target_os = "macos")]
    {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut prio = 0;
        // SAFETY: both out-pointers reference live locals; pthread_self is always valid.
        let rc = unsafe { libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut prio) };
        if rc != 0 {
            return None;
        }
        [Qos::UserInteractive, Qos::UserInitiated, Qos::Utility, Qos::Background].into_iter().find(|q| q.class() as u32 == class as u32)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Ends the process now with `code`, as `_exit(2)` does: no `atexit` handlers, no C++ static
/// destructors, no stdio flush. emu exits this way once its own state is written out (#829), so a
/// native library's static teardown (the GPU renderer's) can't race threads still running in it.
/// Flush what must reach a file before calling it. Windows: `std::process::exit` (emu boots no
/// guest there).
pub fn exit_now(code: i32) -> ! {
    #[cfg(all(unix, simee_profile_training))]
    write_profile();
    #[cfg(unix)]
    // SAFETY: `_exit` takes a plain integer and never returns; it touches no Rust-owned memory,
    // and skipping destructors and exit handlers is its documented purpose.
    unsafe {
        libc::_exit(code)
    }
    #[cfg(not(unix))]
    std::process::exit(code)
}

/// Writes the counters of a build with `-Cprofile-generate` to `LLVM_PROFILE_FILE`. The profiler does that in an exit handler,
/// which [`exit_now`] skips. Only the build that trains a release has this (`scripts/release/pgo.sh`); without
/// `-Cprofile-generate` it doesn't link.
#[cfg(all(unix, simee_profile_training))]
fn write_profile() {
    unsafe extern "C" {
        fn __llvm_profile_write_file() -> std::ffi::c_int;
    }
    // SAFETY: the profiler's runtime, linked in by `-Cprofile-generate`: it takes nothing, and reads only its own counters.
    let failed = unsafe { __llvm_profile_write_file() };
    eprintln!("emu: profile {}", if failed == 0 { "written" } else { "not written" });
}

/// Whether process `pid` exists and hasn't exited.
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    crate::win::process_alive(pid)
}

/// What [`DirWatch::wait`] returned for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirEvent {
    /// An entry of the directory was added, removed or renamed, or the directory or one of its
    /// watched ancestors was removed or renamed (the next [`DirWatch::wait`] watches whatever is
    /// at the path then).
    Changed,
    /// The [`DirWatchStop`] was dropped.
    Stopped,
}

/// Stops a [`DirWatch`] when dropped: its waiting [`DirWatch::wait`] returns [`DirEvent::Stopped`].
pub struct DirWatchStop {
    #[cfg(unix)]
    _writer: std::io::PipeWriter,
}

/// How many of the directory's ancestors a [`DirWatch`] watches for a rename or removal, which
/// takes the directory away from its path without touching it: three cover
/// `TemporaryItems/avd/running`. Only their own removal or rename wakes it, never their entries.
#[cfg(unix)]
const WATCHED_ANCESTORS: usize = 3;

/// A watch on one directory's entries that costs no wakeups while nothing changes (#2722): kqueue
/// vnode events on macOS, inotify on Linux. Windows has none yet (`ReadDirectoryChangesW` would be
/// the call): [`DirWatch::new`] answers `Unsupported` there and callers poll.
pub struct DirWatch {
    #[cfg(unix)]
    imp: watch_imp::Imp,
}

impl DirWatch {
    /// Watches `dir`, which must exist, and returns the handle that stops it.
    pub fn new(dir: &std::path::Path) -> std::io::Result<(DirWatch, DirWatchStop)> {
        #[cfg(unix)]
        {
            let (reader, writer) = std::io::pipe()?;
            let imp = watch_imp::Imp::new(dir, reader)?;
            Ok((DirWatch { imp }, DirWatchStop { _writer: writer }))
        }
        #[cfg(not(unix))]
        {
            let _ = dir;
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no directory watch on this host yet"))
        }
    }

    /// Blocks until the directory changes or the stop handle is dropped. After the directory (or
    /// an ancestor) went away, this first watches the directory now at its path again and returns
    /// [`DirEvent::Changed`] at once (something may have changed before the new watch began); an
    /// error means there is none to watch.
    pub fn wait(&mut self) -> std::io::Result<DirEvent> {
        #[cfg(unix)]
        {
            self.imp.wait()
        }
        #[cfg(not(unix))]
        {
            Ok(DirEvent::Stopped)
        }
    }
}

/// The directory, then up to [`WATCHED_ANCESTORS`] of its ancestors (never the root).
#[cfg(unix)]
fn watched_paths(dir: &std::path::Path) -> impl Iterator<Item = &std::path::Path> {
    dir.ancestors().filter(|p| p.parent().is_some() && !p.as_os_str().is_empty()).take(1 + WATCHED_ANCESTORS)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
mod watch_imp {
    use std::os::fd::{AsFd, AsRawFd, OwnedFd};
    use std::path::{Path, PathBuf};

    use rustix::event::kqueue::{Event, EventFilter, EventFlags, VnodeEvents, kevent, kqueue};

    use super::DirEvent;

    /// Fields drop in order: the kqueue closes before the descriptors it watches.
    pub(super) struct Imp {
        kq: OwnedFd,
        /// The directory, then its watched ancestors; empty once one of them went away.
        dirs: Vec<OwnedFd>,
        stop: std::io::PipeReader,
        path: PathBuf,
    }

    const GONE: VnodeEvents = VnodeEvents::DELETE.union(VnodeEvents::RENAME).union(VnodeEvents::REVOKE);

    impl Imp {
        pub(super) fn new(path: &Path, stop: std::io::PipeReader) -> std::io::Result<Imp> {
            let mut imp = Imp { kq: kqueue()?, dirs: Vec::new(), stop, path: path.to_path_buf() };
            let ev = Event::new(EventFilter::Read(imp.stop.as_fd().as_raw_fd()), EventFlags::ADD | EventFlags::CLEAR, std::ptr::null_mut());
            imp.change(&[ev])?;
            imp.open()?;
            Ok(imp)
        }

        fn open(&mut self) -> std::io::Result<()> {
            use rustix::fs::{Mode, OFlags, open};
            // Closing the old descriptors removes their registrations.
            self.dirs.clear();
            let mut dirs = Vec::new();
            for (i, p) in super::watched_paths(&self.path).enumerate() {
                let fd = match open(p, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()) {
                    Ok(fd) => fd,
                    Err(e) if i == 0 => return Err(e.into()),
                    // An ancestor we may not read: the directory's own watch still works.
                    Err(_) => break,
                };
                let flags = if i == 0 { VnodeEvents::WRITE | GONE } else { GONE };
                let ev = Event::new(
                    EventFilter::Vnode { vnode: fd.as_raw_fd(), flags },
                    EventFlags::ADD | EventFlags::CLEAR,
                    std::ptr::null_mut(),
                );
                self.change(&[ev])?;
                dirs.push(fd);
            }
            self.dirs = dirs;
            Ok(())
        }

        fn change(&self, list: &[Event]) -> std::io::Result<()> {
            let mut none: [std::mem::MaybeUninit<Event>; 0] = [];
            // SAFETY: the change list names `self.stop` or a directory descriptor that `open`
            // keeps in `self.dirs` once registered (a failed registration's closes unregistered);
            // `kq` is declared first, so it closes before them, and a dropped directory
            // descriptor's registration goes with it.
            unsafe { kevent(&self.kq, list, &mut none, Some(std::time::Duration::ZERO)) }?;
            Ok(())
        }

        pub(super) fn wait(&mut self) -> std::io::Result<DirEvent> {
            if self.dirs.is_empty() {
                self.open()?;
                return Ok(DirEvent::Changed);
            }
            loop {
                let mut out: Vec<Event> = Vec::with_capacity(8);
                // SAFETY: as in `change`: every registered descriptor is owned by `self` and
                // outlives the kqueue's registration of it.
                match unsafe { kevent(&self.kq, &[], rustix::buffer::spare_capacity(&mut out), None) } {
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(e) => return Err(e.into()),
                }
                let mut changed = false;
                for e in &out {
                    match e.filter() {
                        EventFilter::Read(_) => return Ok(DirEvent::Stopped),
                        EventFilter::Vnode { flags, .. } => {
                            if flags.intersects(GONE) {
                                self.dirs.clear();
                            }
                            changed = true;
                        }
                        _ => {}
                    }
                }
                if changed {
                    return Ok(DirEvent::Changed);
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod watch_imp {
    use std::os::fd::{AsFd, OwnedFd};
    use std::path::{Path, PathBuf};

    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

    use super::DirEvent;

    pub(super) struct Imp {
        fd: OwnedFd,
        /// Watch descriptors: the directory's, then its ancestors'; empty once one went away.
        wds: Vec<i32>,
        stop: std::io::PipeReader,
        path: PathBuf,
    }

    impl Imp {
        pub(super) fn new(path: &Path, stop: std::io::PipeReader) -> std::io::Result<Imp> {
            let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
            let mut imp = Imp { fd, wds: Vec::new(), stop, path: path.to_path_buf() };
            imp.open()?;
            Ok(imp)
        }

        fn open(&mut self) -> std::io::Result<()> {
            for wd in self.wds.drain(..) {
                let _ = inotify::remove_watch(&self.fd, wd);
            }
            let gone = WatchFlags::DELETE_SELF | WatchFlags::MOVE_SELF | WatchFlags::ONLYDIR;
            let entries = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVED_FROM | WatchFlags::MOVED_TO;
            let mut wds = Vec::new();
            for (i, p) in super::watched_paths(&self.path).enumerate() {
                match inotify::add_watch(&self.fd, p, if i == 0 { gone | entries } else { gone }) {
                    Ok(wd) => wds.push(wd),
                    Err(e) if i == 0 => return Err(e.into()),
                    Err(_) => break,
                }
            }
            self.wds = wds;
            Ok(())
        }

        pub(super) fn wait(&mut self) -> std::io::Result<DirEvent> {
            if self.wds.is_empty() {
                self.open()?;
                return Ok(DirEvent::Changed);
            }
            loop {
                let (ino_ready, stopped) = {
                    let mut fds = [PollFd::new(&self.fd, PollFlags::IN), PollFd::new(&self.stop, PollFlags::IN)];
                    match poll(&mut fds, None) {
                        Ok(_) => {}
                        Err(rustix::io::Errno::INTR) => continue,
                        Err(e) => return Err(e.into()),
                    }
                    (!fds[0].revents().is_empty(), !fds[1].revents().is_empty())
                };
                if stopped {
                    return Ok(DirEvent::Stopped);
                }
                if !ino_ready {
                    continue;
                }
                let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 4096];
                let mut reader = inotify::Reader::new(self.fd.as_fd(), &mut buf);
                let (mut changed, mut gone) = (false, false);
                loop {
                    match reader.next() {
                        // Only the current watches count: removing old ones queues their
                        // `IN_IGNORED`, which must not look like a change.
                        Ok(ev) if self.wds.contains(&ev.wd()) => {
                            changed = true;
                            gone |= ev.events().intersects(ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::IGNORED);
                        }
                        Ok(_) | Err(rustix::io::Errno::INTR) => {}
                        Err(_) => break,
                    }
                }
                if gone {
                    // A moved directory keeps its watches; the path is what counts.
                    for wd in self.wds.drain(..) {
                        let _ = inotify::remove_watch(&self.fd, wd);
                    }
                }
                if changed {
                    return Ok(DirEvent::Changed);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_start_of_the_host_keeps_its_name() {
        let id = host_boot().expect("this host says");
        assert!(id.len() >= 32 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'), "{id}");
        assert_eq!(host_boot(), Some(id));
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn memory_freed_between_blocks_still_in_use_goes_back_to_the_host() {
        // 64 MiB in blocks below glibc's mmap threshold, so they come from a heap. Every 16th stays,
        // so freeing the others can't shrink the heap and only a trim returns them.
        let blocks: Vec<Vec<u8>> = (0..1024).map(|_| vec![1u8; 64 << 10]).collect();
        let kept: Vec<Vec<u8>> = blocks.into_iter().enumerate().filter_map(|(i, b)| (i % 16 == 0).then_some(b)).collect();
        let back = trim_heap_later(std::time::Duration::ZERO, false).expect("a thread").join().expect("trims");
        assert!(back >= 32 << 20, "{back} bytes went back");
        assert_eq!(std::hint::black_box(kept).len(), 64);
    }

    #[test]
    fn foreground_role_applies_and_reads_back() {
        let applied = set_foreground_role();
        assert_eq!(applied, cfg!(target_os = "macos"));
        assert_eq!(foreground_role(), cfg!(target_os = "macos").then_some(true));
    }

    /// A thread's QoS reads back, and a thread it spawns afterwards does NOT inherit it (it starts
    /// at QOS_CLASS_DEFAULT): device workers started from a vCPU thread must set their own.
    #[test]
    fn qos_is_set_per_thread_and_not_inherited() {
        let (own, child) = std::thread::spawn(|| {
            set_qos(Qos::UserInitiated);
            let own = qos();
            let child = std::thread::spawn(qos).join().expect("child");
            (own, child)
        })
        .join()
        .expect("thread");
        if cfg!(target_os = "macos") {
            assert_eq!(own, Some(Qos::UserInitiated));
        } else {
            assert_eq!(own, None, "a no-op off macOS");
        }
        assert_eq!(child, None, "a spawned thread starts at QOS_CLASS_DEFAULT");
        for q in [Qos::UserInteractive, Qos::Utility, Qos::Background] {
            let back = std::thread::spawn(move || {
                set_qos(q);
                qos()
            })
            .join()
            .expect("thread");
            assert_eq!(back, cfg!(target_os = "macos").then_some(q));
        }
    }

    /// A foreign thread's callback sets its class once; a thread `set_qos` classed keeps it.
    #[test]
    fn set_once_applies_once_per_thread_and_never_over_set_qos() {
        use std::cell::Cell;
        let slot = Cell::new(None);
        let mut applied = Vec::new();
        assert!(set_once(&slot, Qos::UserInteractive, |q| applied.push(q)));
        assert!(!set_once(&slot, Qos::Utility, |q| applied.push(q)), "second call is a read");
        assert_eq!(applied, [Qos::UserInteractive]);

        let (first, second, read) = std::thread::spawn(|| {
            let first = set_qos_once(Qos::UserInteractive);
            let second = set_qos_once(Qos::UserInteractive);
            (first, second, qos())
        })
        .join()
        .expect("thread");
        assert!(first && !second);
        assert_eq!(read, cfg!(target_os = "macos").then_some(Qos::UserInteractive));

        let own = std::thread::spawn(|| {
            set_qos(Qos::UserInitiated);
            (set_qos_once(Qos::UserInteractive), qos())
        })
        .join()
        .expect("thread");
        assert!(!own.0, "a thread set_qos classed is left alone");
        assert_eq!(own.1, cfg!(target_os = "macos").then_some(Qos::UserInitiated));
    }

    /// The farm profile lowers the two top classes by one and leaves the rest (#2721); off, every
    /// class is itself. The profile itself is process-wide, so `tests/farm_profile.rs` runs it in
    /// its own process.
    #[test]
    fn the_farm_profile_lowers_the_top_two_classes_by_one() {
        let all = [Qos::UserInteractive, Qos::UserInitiated, Qos::Utility, Qos::Background];
        let farm: Vec<Qos> = all.iter().map(|q| q.in_profile(true)).collect();
        assert_eq!(farm, [Qos::UserInitiated, Qos::Utility, Qos::Utility, Qos::Background]);
        for q in all {
            assert_eq!(q.in_profile(false), q);
        }
        assert!(!farm_profile(), "off unless emu asks for it");
    }

    /// The frame thread's class holds (and counts as `set_qos` for `set_qos_once`); the tier it
    /// brings has no read-back, so a Mac run of the plan's step 0 is what shows it.
    #[test]
    fn set_frame_thread_classes_the_thread() {
        let (class, once) = std::thread::spawn(|| {
            set_frame_thread();
            (qos(), set_qos_once(Qos::Utility))
        })
        .join()
        .expect("thread");
        assert_eq!(class, cfg!(target_os = "macos").then_some(Qos::UserInteractive));
        assert!(!once, "set_qos_once leaves a classed thread alone");
    }

    /// A latency tier and a class exclude each other on macOS, in either order: the tier's policy
    /// removes the class, and a thread without one is refused one. What macOS CI read back (#1626's
    /// runs); off macOS both read `None`. A class alone holds (above).
    #[test]
    fn a_latency_tier_and_a_class_exclude_each_other() {
        let read = |tier_first: bool| {
            std::thread::spawn(move || {
                if tier_first {
                    set_timer_latency_tier0();
                    set_qos(Qos::UserInteractive);
                } else {
                    set_qos(Qos::UserInteractive);
                    set_timer_latency_tier0();
                }
                qos()
            })
            .join()
            .expect("thread")
        };
        assert_eq!(read(true), None, "the tier first: the class is refused");
        assert_eq!(read(false), None, "the class first: the tier removes it");
    }

    #[test]
    fn realtime_checks_what_the_kernel_checks() {
        let frame = 16_666_667;
        assert!(Realtime::new(frame, 2_000_000, 8_000_000).is_ok());
        assert_eq!(Realtime::new(frame, 10_000, 1_000_000), Err(RealtimeError::Computation(10_000)));
        assert_eq!(Realtime::new(frame, 60_000_000, 60_000_000), Err(RealtimeError::Computation(60_000_000)));
        assert!(matches!(Realtime::new(frame, 4_000_000, 2_000_000), Err(RealtimeError::Constraint { .. })));
        assert!(matches!(Realtime::new(frame, 2_000_000, 20_000_000), Err(RealtimeError::Period { .. })));
        assert!(Realtime::new(0, 2_000_000, 20_000_000).is_ok(), "aperiodic: no period to fit");
        // Below half the constraint the kernel keeps half of it.
        let r = Realtime::new(frame, 1_000_000, 8_000_000).expect("valid");
        assert_eq!(r.computation_ns(), 4_000_000);
        assert_eq!(Realtime::new(frame, 6_000_000, 8_000_000).expect("valid").computation_ns(), 6_000_000);
    }

    /// Nanoseconds to absolute time and back on Apple silicon's 125/3 timebase and Intel's 1/1.
    #[test]
    fn realtime_converts_to_absolute_time_and_back() {
        let r = Realtime::new(16_666_667, 2_000_000, 8_000_000).expect("valid");
        assert_eq!(r.absolute(125, 3).expect("fits"), [400_000, 48_000, 192_000]);
        let back = Realtime::from_absolute(r.absolute(125, 3).expect("fits"), 125, 3);
        assert_eq!((back.period_ns(), back.constraint_ns()), (16_666_666, 8_000_000));
        assert_eq!(r.absolute(1, 1).expect("fits"), [16_666_667, 2_000_000, 8_000_000]);
        // 50 ms at 3/125 units a ns is fine; 200 s is past u32.
        let long = Realtime::new(0, 2_000_000, 8_000_000_000).expect("valid");
        assert_eq!(long.absolute(1, 1), Err(RealtimeError::Overflow));
    }

    /// Off macOS nothing is applied and nothing reads back; on a Mac the policy reads back as
    /// asked (the computation as the kernel kept it) and a thread that never asked has none.
    #[test]
    fn realtime_applies_and_reads_back() {
        let r = Realtime::new(16_666_667, 4_000_000, 8_000_000).expect("valid");
        let (before, applied, after) = std::thread::spawn(move || (realtime(), set_realtime(r), realtime())).join().expect("thread");
        assert_eq!(before, None);
        if cfg!(target_os = "macos") {
            assert_eq!(applied, Ok(true));
            let got = after.expect("real-time after set");
            // Whole timebase units: within one unit (125/3 ns) of the request.
            assert!(got.period_ns().abs_diff(r.period_ns()) < 42 && got.constraint_ns().abs_diff(r.constraint_ns()) < 42);
            assert!(got.computation_ns().abs_diff(r.computation_ns()) < 42);
        } else {
            assert_eq!(applied, Ok(false));
            assert_eq!(after, None);
        }
    }

    #[test]
    fn a_new_thread_takes_the_start_class_only_without_its_own() {
        assert_eq!(start_class(None, Some(Qos::UserInitiated)), Some(Qos::UserInitiated));
        assert_eq!(start_class(Some(Qos::Utility), Some(Qos::UserInitiated)), None, "a classed thread keeps its class");
        assert_eq!(start_class(None, None), None);
        for q in [Qos::UserInteractive, Qos::UserInitiated, Qos::Utility, Qos::Background] {
            assert_eq!(qos_from_code(qos_code(q)), Some(q));
        }
        assert_eq!(qos_from_code(0), None);
    }

    /// Makes the test binary the child of [`class_new_threads_classes_threads_started_after_it`]:
    /// the hook is process-wide, so it runs where no other test's threads see it.
    const HOOK_CHILD: &str = "EMU_HVF_CLASS_NEW_THREADS_CHILD";

    #[test]
    fn class_new_threads_child() {
        if std::env::var_os(HOOK_CHILD).is_none() {
            return;
        }
        let before = std::thread::spawn(qos).join().expect("thread");
        let installed = class_new_threads(Qos::UserInitiated);
        let plain = std::thread::spawn(qos).join().expect("thread");
        let own = std::thread::spawn(|| {
            set_qos(Qos::Utility);
            qos()
        })
        .join()
        .expect("thread");
        let once = std::thread::spawn(|| (set_qos_once(Qos::UserInteractive), qos())).join().expect("thread");
        println!("result={before:?},{installed},{plain:?},{own:?},{once:?}");
    }

    /// A thread started after the hook begins at its class; one before it, and off macOS, at the
    /// default; a thread that sets its own class keeps it, and `set_qos_once` still raises one.
    #[test]
    fn class_new_threads_classes_threads_started_after_it() {
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "host::tests::class_new_threads_child", "--nocapture", "--test-threads=1"])
            .env(HOOK_CHILD, "1")
            .output()
            .expect("run the child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let want = if cfg!(target_os = "macos") {
            "result=None,true,Some(UserInitiated),Some(Utility),(true, Some(UserInteractive))"
        } else {
            "result=None,false,None,None,(true, None)"
        };
        assert!(stdout.contains(want), "{stdout}");
    }

    /// Makes the test binary the child of [`exit_now_skips_exit_handlers_and_keeps_the_code`].
    #[cfg(unix)]
    const EXIT_CHILD: &str = "EMU_HVF_EXIT_NOW_CHILD";

    /// The child's half: registers an exit handler that would print, then exits with 7.
    #[cfg(unix)]
    #[test]
    fn exit_now_child() {
        if std::env::var_os(EXIT_CHILD).is_none() {
            return;
        }
        extern "C" fn handler() {
            println!("atexit ran");
        }
        // SAFETY: registers a plain `extern "C" fn()` that touches no borrowed state.
        assert_eq!(unsafe { libc::atexit(handler) }, 0);
        exit_now(7);
    }

    /// `exit_now` exits with its code and runs no exit handlers (`exit` runs C++ static
    /// destructors among them).
    #[cfg(unix)]
    #[test]
    fn exit_now_skips_exit_handlers_and_keeps_the_code() {
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "host::tests::exit_now_child", "--nocapture", "--test-threads=1"])
            .env(EXIT_CHILD, "1")
            .output()
            .expect("run the child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(7), "{stdout}");
        assert!(!stdout.contains("atexit ran"), "{stdout}");
    }

    #[cfg(windows)]
    #[test]
    fn this_process_is_alive_and_an_exited_child_is_not() {
        assert!(process_alive(std::process::id()));
        let mut child = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().expect("spawn");
        let pid = child.id();
        child.wait().expect("wait");
        assert!(!process_alive(pid), "an exited process is gone even while a handle to it is open");
    }

    /// A fresh, empty directory for one watch test.
    #[cfg(unix)]
    fn watched_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("emu-hvf-watch-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    /// Runs `wait` on another thread and returns what it saw within 5 s (`None`: still waiting).
    #[cfg(unix)]
    fn wait_off_thread(mut watch: DirWatch) -> std::sync::mpsc::Receiver<(std::io::Result<DirEvent>, DirWatch)> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let r = watch.wait();
            let _ = tx.send((r, watch));
        });
        rx
    }

    /// A removed entry wakes the watch with no polling period, and dropping the stop handle ends
    /// a wait at once (#2722).
    #[cfg(unix)]
    #[test]
    fn a_directory_watch_wakes_on_a_removed_entry_and_on_stop() {
        let dir = watched_dir("entry");
        let file = dir.join("pid_1.ini");
        std::fs::write(&file, "x").expect("write");
        let (watch, stop) = DirWatch::new(&dir).expect("watch");
        let rx = wait_off_thread(watch);
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "nothing changed yet");
        std::fs::remove_file(&file).expect("remove");
        let (r, watch) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("woke");
        assert_eq!(r.expect("wait"), DirEvent::Changed);
        let rx = wait_off_thread(watch);
        drop(stop);
        let (r, _) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("stopped");
        assert_eq!(r.expect("wait"), DirEvent::Stopped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The directory itself removed: the watch says so, then watches the one made again at its
    /// path (answering `Changed` at once), and sees that one's entries.
    #[cfg(unix)]
    #[test]
    fn a_directory_watch_follows_its_path_after_the_directory_goes() {
        let dir = watched_dir("gone");
        let (watch, _stop) = DirWatch::new(&dir).expect("watch");
        let rx = wait_off_thread(watch);
        std::fs::remove_dir_all(&dir).expect("remove the directory");
        let (r, mut watch) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("woke");
        assert_eq!(r.expect("wait"), DirEvent::Changed);
        assert!(watch.wait().is_err(), "nothing at the path to watch");
        std::fs::create_dir_all(&dir).expect("again");
        assert_eq!(watch.wait().expect("rewatch"), DirEvent::Changed, "a new watch answers at once");
        let rx = wait_off_thread(watch);
        std::fs::write(dir.join("pid_2.ini"), "y").expect("write");
        let (r, _) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("woke");
        assert_eq!(r.expect("wait"), DirEvent::Changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An ancestor renamed takes the directory away from its path without touching it (#832's
    /// purge, a tree moved aside): the watch wakes, and then watches what is at the path.
    #[cfg(unix)]
    #[test]
    fn a_directory_watch_wakes_when_an_ancestor_is_renamed() {
        let root = watched_dir("ancestor");
        let dir = root.join("avd/running");
        std::fs::create_dir_all(&dir).expect("dir");
        let (watch, _stop) = DirWatch::new(&dir).expect("watch");
        let rx = wait_off_thread(watch);
        let aside = root.with_extension("aside");
        let _ = std::fs::remove_dir_all(&aside);
        std::fs::rename(&root, &aside).expect("move the tree aside");
        let (r, mut watch) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("woke");
        assert_eq!(r.expect("wait"), DirEvent::Changed);
        std::fs::create_dir_all(&dir).expect("again");
        assert_eq!(watch.wait().expect("rewatch"), DirEvent::Changed);
        let rx = wait_off_thread(watch);
        std::fs::write(aside.join("avd/running/old.ini"), "z").expect("write into the old tree");
        assert!(rx.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "the old tree is no longer watched");
        std::fs::write(dir.join("new.ini"), "z").expect("write");
        let (r, _) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("woke");
        assert_eq!(r.expect("wait"), DirEvent::Changed);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&aside);
    }

    #[cfg(not(unix))]
    #[test]
    fn no_directory_watch_off_unix_yet() {
        let e = DirWatch::new(&std::env::temp_dir()).err().expect("unsupported");
        assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
    }
}
