//! Whether a process exists, for the modules that clean up after one that is gone.

/// Whether process `pid` exists (signal 0). Where that can't be asked, it is taken to.
pub fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Another user's process answers EPERM: it exists.
        i32::try_from(pid).ok().and_then(rustix::process::Pid::from_raw).is_some_and(|p| match rustix::process::test_kill_process(p) {
            Ok(()) => true,
            Err(e) => e == rustix::io::Errno::PERM,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}
