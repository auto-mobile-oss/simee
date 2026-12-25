//! The "UI thread" gfxstream's GL post worker posts on.
//!
//! On macOS the renderer's GL post worker never draws on its own thread: each compose and post is
//! handed to the emulator's UI thread through `gfxstream_window_ops::runOnUiThread`
//! (`PostWorker::runTask`, `post_worker.cpp`), as Cocoa wants GL drawing there. The stock
//! emulator installs its Qt UI thread; a host without window ops gets the renderer's default, a
//! no-op, so the first `rcCompose` waits forever on a task nothing runs (#1542). This module
//! installs window ops whose UI thread is one emu owns: every task runs there, in order, on the
//! one thread whose GL context the post worker binds.
//!
//! The struct is five function pointers, in the order the 37.2 and 37.3 renderers read them
//! (`set_gfxstream_window_operations` copies 0x28 bytes; `runTask` calls +0x8, the screenshot
//! path +0x0, `PostWorkerGl::postImpl` +0x10, +0x18 and +0x20).

use std::ffi::{c_int, c_void};
use std::sync::mpsc::{Sender, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;

/// `gfxstream_window_ops`.
#[repr(C)]
pub(crate) struct WindowOps {
    is_current_thread_ui_thread: extern "C" fn() -> bool,
    run_on_ui_thread: extern "C" fn(Option<UiTask>, *mut c_void, bool),
    paint_multi_display_window: extern "C" fn(u32, u32) -> bool,
    is_folded: extern "C" fn() -> bool,
    get_folded_area: extern "C" fn(*mut c_int, *mut c_int, *mut c_int, *mut c_int) -> bool,
}

type UiTask = extern "C" fn(*mut c_void);

/// A task and its argument, sent to the UI thread. The pointer is the renderer's, valid until
/// the task runs (the renderer frees it in the trampoline).
struct Job {
    task: UiTask,
    data: usize,
    done: Option<SyncSender<()>>,
}

struct UiThread {
    id: ThreadId,
    jobs: Mutex<Sender<Job>>,
}

static UI: OnceLock<UiThread> = OnceLock::new();

/// Starts the UI thread (once per process) and returns the ops that hand it work.
pub(crate) fn ops() -> &'static WindowOps {
    UI.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let handle = std::thread::Builder::new()
            .name("gfx-ui".into())
            .spawn(move || {
                for job in rx {
                    (job.task)(job.data as *mut c_void);
                    if let Some(done) = job.done {
                        let _ = done.send(());
                    }
                }
            })
            .expect("spawning the renderer's UI thread");
        UiThread { id: handle.thread().id(), jobs: Mutex::new(tx) }
    });
    &OPS
}

static OPS: WindowOps = WindowOps { is_current_thread_ui_thread, run_on_ui_thread, paint_multi_display_window, is_folded, get_folded_area };

fn on_ui_thread() -> bool {
    UI.get().is_some_and(|ui| ui.id == std::thread::current().id())
}

extern "C" fn is_current_thread_ui_thread() -> bool {
    on_ui_thread()
}

extern "C" fn run_on_ui_thread(task: Option<UiTask>, data: *mut c_void, wait: bool) {
    let Some(task) = task else { return };
    let Some(ui) = UI.get() else { return };
    if on_ui_thread() {
        // Already there: queuing and waiting would deadlock, and order is kept either way.
        task(data);
        return;
    }
    let (done, finished) = if wait {
        let (tx, rx) = sync_channel(1);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let sent = ui.jobs.lock().unwrap_or_else(|e| e.into_inner()).send(Job { task, data: data as usize, done });
    if sent.is_err() {
        return;
    }
    if let Some(rx) = finished {
        let _ = rx.recv();
    }
}

extern "C" fn paint_multi_display_window(_display: u32, _texture: u32) -> bool {
    false
}

extern "C" fn is_folded() -> bool {
    false
}

extern "C" fn get_folded_area(_x: *mut c_int, _y: *mut c_int, _w: *mut c_int, _h: *mut c_int) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RAN: AtomicUsize = AtomicUsize::new(0);
    static ON_UI: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn count(data: *mut c_void) {
        RAN.fetch_add(data as usize, Ordering::SeqCst);
        if is_current_thread_ui_thread() {
            ON_UI.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn tasks_run_in_order_on_the_ui_thread_and_a_wait_returns_after_its_task() {
        let ops = ops();
        assert!(!(ops.is_current_thread_ui_thread)());
        (ops.run_on_ui_thread)(Some(count), 1 as *mut c_void, false);
        (ops.run_on_ui_thread)(Some(count), 2 as *mut c_void, false);
        // Jobs run in order, so the waited one finishes after both above.
        (ops.run_on_ui_thread)(Some(count), 4 as *mut c_void, true);
        assert_eq!(RAN.load(Ordering::SeqCst), 7);
        assert_eq!(ON_UI.load(Ordering::SeqCst), 3);
        (ops.run_on_ui_thread)(None, std::ptr::null_mut(), true);
        assert!(!(ops.paint_multi_display_window)(0, 0) && !(ops.is_folded)());
        assert!(!(ops.get_folded_area)(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()));
    }
}
