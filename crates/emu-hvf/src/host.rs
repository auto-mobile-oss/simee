//! Host thread and process operations that std and rustix don't wrap. Hole punching lives in
//! `emu-sparse`.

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
/// pthread_create() without an attribute specifying a QOS class"), so each thread that matters
/// sets its own.
pub fn set_qos(qos: Qos) {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: plain value arguments; affects only the calling thread's scheduling.
        let _ = unsafe { libc::pthread_set_qos_class_self_np(qos.class(), 0) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = qos;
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
    #[cfg(unix)]
    // SAFETY: `_exit` takes a plain integer and never returns; it touches no Rust-owned memory,
    // and skipping destructors and exit handlers is its documented purpose.
    unsafe {
        libc::_exit(code)
    }
    #[cfg(not(unix))]
    std::process::exit(code)
}

/// Whether process `pid` exists and hasn't exited.
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    crate::win::process_alive(pid)
}

#[cfg(test)]
mod tests {

    use super::*;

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
}
