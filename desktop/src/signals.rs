//! SIGINT and SIGTERM quit the app the way ⌘Q does (#553): every window's `App::on_quit` runs
//! (settings saved, capture threads and owned streams stopped), then the event loop ends.
//!
//! [`watch`] puts `signal-hook`'s iterator on a thread of its own: the signal handler only writes
//! to signal-hook's self-pipe, and that thread calls `quit`, which for the app is
//! `rune::AppHandle::quit`: it works from any thread and wakes the event loop. A second signal
//! while the first quit is still running exits at once with 128 + the signal, so a stuck
//! shutdown never needs SIGKILL.
//!
//! On Windows (#2009) the console's Ctrl+C and Ctrl+Break do the same. The C runtime turns them
//! into SIGINT and SIGBREAK, which `signal-hook`'s `flag` registers safely there (its iterator and
//! self-pipe are unix only), so a thread looks at the flag every [`POLL`] and calls `quit`; a second
//! press exits with 128 + its signal, as on unix. Windows' logoff, shutdown and Restart Manager
//! (`WM_QUERYENDSESSION`, `WM_ENDSESSION`) need nothing here: Rune's own session window runs every
//! window's `App::on_quit` for them. Closing the console window ends the process as before (the C
//! runtime has no signal for `CTRL_CLOSE_EVENT`), and a release build, a GUI app, has no console.

#[cfg(unix)]
use signal_hook::consts::{SIGINT, SIGTERM};

/// Watches SIGINT and SIGTERM from now on; the first calls `quit`. Call it once per process.
#[cfg(unix)]
pub fn watch(quit: impl Fn() + Send + 'static) -> std::io::Result<()> {
    watch_signals(&[SIGINT, SIGTERM], quit, |sig| std::process::exit(128 + sig))
}

/// [`watch`] for `signals`, with what a second signal does as `again` (a test cannot exit).
#[cfg(unix)]
fn watch_signals(signals: &[i32], quit: impl Fn() + Send + 'static, again: impl Fn(i32) + Send + 'static) -> std::io::Result<()> {
    let mut signals = signal_hook::iterator::Signals::new(signals)?;
    std::thread::Builder::new().name("simee-signals".into()).spawn(move || {
        let mut asked = false;
        for sig in signals.forever() {
            if asked {
                again(sig);
            } else {
                asked = true;
                quit();
            }
        }
    })?;
    Ok(())
}

/// The C runtime's signal for Ctrl+Break (`SIGBREAK` in MSVC's `signal.h`; `libc` doesn't name it).
#[cfg(windows)]
const SIGBREAK: i32 = 21;

/// How often the Windows watcher looks at the flag the handler sets: a press quits within this.
#[cfg(windows)]
const POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Watches Ctrl+C and Ctrl+Break (SIGINT and SIGBREAK) from now on; the first calls `quit`. Call it
/// once per process.
#[cfg(windows)]
pub fn watch(quit: impl Fn() + Send + 'static) -> std::io::Result<()> {
    use signal_hook::consts::SIGINT;
    watch_signals(&[SIGINT, SIGBREAK], quit, |sig| std::process::exit(128 + sig))
}

/// [`watch`] for `signals`, with what a second signal does as `again` (a test cannot exit). The
/// handler stores the signal's number; the watcher thread takes it.
#[cfg(windows)]
fn watch_signals(signals: &[i32], quit: impl Fn() + Send + 'static, again: impl Fn(i32) + Send + 'static) -> std::io::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let seen = Arc::new(AtomicUsize::new(0));
    for &sig in signals {
        let value = usize::try_from(sig).map_err(|_| std::io::Error::other(format!("signal {sig}")))?;
        signal_hook::flag::register_usize(sig, seen.clone(), value)?;
    }
    std::thread::Builder::new().name("simee-signals".into()).spawn(move || {
        let mut asked = false;
        loop {
            std::thread::sleep(POLL);
            let Ok(sig) = i32::try_from(seen.swap(0, Ordering::SeqCst)) else { continue };
            if sig == 0 {
                continue;
            }
            if asked {
                again(sig);
            } else {
                asked = true;
                quit();
            }
        }
    })?;
    Ok(())
}

/// Neither unix nor Windows (no desktop target is): nothing to watch.
#[cfg(not(any(unix, windows)))]
pub fn watch(_quit: impl Fn() + Send + 'static) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// Two signals the test process can take without ending: SIGUSR1 and SIGUSR2 stand in for
    /// SIGINT and SIGTERM on unix; on Windows SIGTERM (which nothing but `raise` sends there)
    /// stands in for Ctrl+C, then Ctrl+Break.
    #[cfg(unix)]
    const STAND_INS: [i32; 2] = [signal_hook::consts::SIGUSR1, signal_hook::consts::SIGUSR2];
    #[cfg(windows)]
    const STAND_INS: [i32; 2] = [signal_hook::consts::SIGTERM, SIGBREAK];

    #[test]
    fn the_first_signal_quits_and_a_second_takes_the_exit() {
        let [first, second] = STAND_INS;
        let quits = Arc::new(AtomicUsize::new(0));
        let again = Arc::new(AtomicI32::new(0));
        let (tx, rx) = mpsc::channel();
        let (q, a) = (quits.clone(), again.clone());
        let tx2 = tx.clone();
        watch_signals(
            &STAND_INS,
            move || {
                q.fetch_add(1, Ordering::SeqCst);
                tx.send(()).unwrap();
            },
            move |sig| {
                a.store(sig, Ordering::SeqCst);
                tx2.send(()).unwrap();
            },
        )
        .unwrap();
        signal_hook::low_level::raise(first).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).expect("the first signal quits");
        assert_eq!(quits.load(Ordering::SeqCst), 1);
        assert_eq!(again.load(Ordering::SeqCst), 0);
        signal_hook::low_level::raise(second).unwrap();
        rx.recv_timeout(Duration::from_secs(5)).expect("the second signal takes the exit");
        assert_eq!(quits.load(Ordering::SeqCst), 1, "a second signal does not quit again");
        assert_eq!(again.load(Ordering::SeqCst), second);
    }
}
