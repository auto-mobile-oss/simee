//! A device's shared pointer mark, locked (#2192): `<device data>/simee/pointer-mark` holds the
//! [`Mover`] that last moved the pointer, and the OS file lock (flock on unix, `LockFileEx` on
//! Windows) on `pointer-mark.lock` beside it, held from before a call's first move to its end,
//! keeps two simee processes (a server, the desktop, a CLI call) from moving one pointer at once.
//! The text and the lock are separate files because a Windows lock is mandatory: nobody else could
//! read a locked mark to see that its holder keeps a button down. The kernel drops the lock when
//! its holder exits, however it exits. While a call leaves a button held, the input worker keeps the lock ([`Kept`]) for the
//! boot it was taken in, so no other process homes through the button. The iOS backend's
//! `pointer` and `scroll` use it; the decisions here (wait, refuse, keep, let go) need only a file,
//! so they are tested on any host.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sim_core::pointer::{self, Held, Mover, Press};
use sim_core::reuse::BootKey;

/// The open `pointer-mark.lock`, locked by this process: unlocked when dropped, not only closed
/// (#2849). A flock belongs to the open file description, which a child spawned meanwhile on
/// another thread shares until it execs; closing this fd alone would leave the lock held by that
/// copy, and another process would be turned away as if a button were still held.
struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // Nothing to do on failure: closing the fd still lets go once the child's copy goes.
        let _ = self.0.unlock();
    }
}

impl std::ops::Deref for Lock {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

/// A device's pointer mark, locked by this process for one call. Released on drop, or kept by
/// [`PointerMark::finish`] while the call leaves a button held.
pub(crate) struct PointerMark {
    /// The open `pointer-mark.lock`, locked.
    lock: Lock,
    /// The open mark file, written only while `lock` is held.
    text: File,
    path: PathBuf,
    boot: Option<BootKey>,
    /// The mark as read when taken (`None`: none yet, or unreadable, so the call homes).
    last: Option<Mover>,
    /// The mark this call wrote ([`PointerMark::claim`]), rewritten once it ends to say what it
    /// left held.
    mine: Option<Mover>,
}

/// The mark's lock, kept by the input worker between calls while a button is held: for the boot
/// it was taken in, and only while the mark file is the one it locked.
pub(crate) struct Kept {
    lock: Lock,
    text: File,
    path: PathBuf,
    boot: Option<BootKey>,
    /// The mark written last, which says a button is held.
    mark: Option<Mover>,
}

impl Kept {
    /// Lets go of the lock, the mark saying nothing is held: the boot that held the button ended
    /// (shut down, erased, deleted or rebooted), so the guest let go of it.
    pub(crate) fn release(mut self) {
        if let Some(mark) = self.mark {
            write(&mut self.text, Mover { press: Press::Up, ..mark });
        }
    }

    /// Lets go of `kept` once the device is in another boot than the one it was taken in: any
    /// call on the holder's input worker that sees the reboot (another process's, say) frees the
    /// pointer for every process, not only the holder's next `pointer` call.
    pub(crate) fn drop_stale(kept: &mut Option<Kept>, boot: Option<BootKey>) {
        if kept.as_ref().is_some_and(|k| boot.is_none() || k.boot != boot)
            && let Some(k) = kept.take()
        {
            k.release();
        }
    }

    /// Whether this lock still guards the device's mark at `path` in `boot`: not after a reboot,
    /// or once either file was removed (an `erase` wipes the device's data) and maybe made again.
    fn guards(&self, path: &Path, boot: Option<BootKey>) -> bool {
        boot.is_some() && boot == self.boot && self.path == path && same_file(&self.lock, &lock_path(path)) && same_file(&self.text, path)
    }
}

/// Whether the open `file` is the one at `path` now (Windows has no inode: there an open file
/// can't be removed, so the path is always the same file).
fn same_file(file: &File, path: &Path) -> bool {
    use sim_core::hostfs::MetadataExt;
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(kept), Ok(now)) => (kept.dev(), kept.ino()) == (now.dev(), now.ino()),
        _ => false,
    }
}

/// The lock file beside the mark at `path`: `pointer-mark.lock`.
fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

impl PointerMark {
    /// Takes the mark at `path` for process `owner` in `boot`: the lock `kept` (this process's,
    /// while it holds a button) when it still guards the mark, else `pointer-mark.lock`'s, waiting up to
    /// `wait` for another process that moves the pointer or clicks. `None` at once when that
    /// process holds a button between calls ([`pointer::held_elsewhere`]), which a wait wouldn't
    /// end. A `kept` lock that no longer guards the mark is let go ([`Kept::release`]).
    pub(crate) fn hold(
        path: &Path,
        owner: u64,
        boot: Option<BootKey>,
        kept: &mut Option<Kept>,
        wait: Duration,
    ) -> Result<Option<Self>, String> {
        if let Some(k) = kept.take() {
            if k.guards(path, boot) {
                return Ok(Some(Self::read(k.lock, k.text, path, boot)));
            }
            k.release();
        }
        let fail = |e: std::io::Error| format!("taking the device's pointer mark ({}): {e}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let open = |at: &Path| OpenOptions::new().create(true).truncate(false).read(true).write(true).open(at).map_err(fail);
        let lock = open(&lock_path(path))?;
        let deadline = Instant::now() + wait;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if pointer::held_elsewhere(&std::fs::read_to_string(path).unwrap_or_default(), owner) => {
                    return Ok(None);
                }
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => sleep(Duration::from_millis(10)),
                Err(TryLockError::WouldBlock) => {
                    return Err(format!(
                        "another simee process has been moving this device's pointer for {}s; try again when it's done",
                        wait.as_secs()
                    ));
                }
                Err(TryLockError::Error(e)) => return Err(fail(e)),
            }
        }
        let lock = Lock(lock);
        // Opened once the lock is held, so a removed mark file is made again under it.
        let text = open(path)?;
        Ok(Some(Self::read(lock, text, path, boot)))
    }

    /// The mark file `text` under the held `lock`, with the mark it holds read from its start.
    fn read(lock: Lock, mut text: File, path: &Path, boot: Option<BootKey>) -> Self {
        let mut s = String::new();
        let last = text.rewind().and_then(|()| text.read_to_string(&mut s)).ok().and_then(|_| Mover::parse(&s));
        Self { lock, text, path: path.to_owned(), boot, last, mine: None }
    }

    /// The boot the mark was taken in: the one a call records what it leaves held under.
    pub(crate) fn boot(&self) -> Option<BootKey> {
        self.boot
    }

    /// The mark as read when taken.
    pub(crate) fn last(&self) -> Option<Mover> {
        self.last
    }

    /// Writes process `owner`'s next mark, before the call moves the pointer, saying what it does
    /// with the buttons (`press`, [`Press::during`]): the mark written, or `None` when it couldn't
    /// be (the next call homes).
    pub(crate) fn claim(&mut self, owner: u64, press: Press) -> Option<Mover> {
        let mine = Mover { press, ..Mover::next(self.last, owner) };
        let written = write(&mut self.text, mine);
        self.last = Some(mine);
        self.mine = Some(mine);
        written.then_some(mine)
    }

    /// Ends the call, leaving `held`: the mark says what it left ([`Press::after`]), and while a
    /// button is down the lock is kept (returned, for the input worker); else it goes with the
    /// mark. A failed call (`Lost`) lets go too: its mark says held, so the next process to take
    /// the lock lets go of the buttons ([`Mover::left_down`]) instead of being kept off.
    pub(crate) fn finish(mut self, held: Held) -> Option<Kept> {
        let press = Press::after(held);
        let mark = self.mine.map(|mine| Mover { press, ..mine });
        if let Some(mark) = mark
            && self.mine.is_some_and(|mine| mine.press != press)
        {
            write(&mut self.text, mark);
        }
        matches!(held, Held::Down { .. }).then_some(Kept { lock: self.lock, text: self.text, path: self.path, boot: self.boot, mark })
    }
}

fn write(file: &mut File, mark: Mover) -> bool {
    file.set_len(0).and_then(|()| file.rewind()).and_then(|()| file.write_all(mark.render().as_bytes())).is_ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use sim_core::geometry::Point;

    const SERVER: u64 = 1;
    const DESKTOP: u64 = 2;
    const NO_WAIT: Duration = Duration::from_millis(30);
    /// How long a test waits for a lock that is free or about to be. Another test's `fork` (a
    /// spawned child) holds a copy of every open fd, this lock's included, until it execs, which
    /// takes long on a loaded host; a wait costs nothing once the lock is free.
    const FREE_WAIT: Duration = Duration::from_secs(30);

    fn boot(n: u64) -> Option<BootKey> {
        BootKey::of(true, Some(n), None)
    }

    fn down() -> Held {
        Held::Down { at: Point::new(10.0, 20.0), buttons: 1 }
    }

    fn mark_at(path: &Path) -> Option<Mover> {
        Mover::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    fn take(path: &Path, owner: u64, boot: Option<BootKey>, kept: &mut Option<Kept>) -> Result<Option<PointerMark>, String> {
        PointerMark::hold(path, owner, boot, kept, FREE_WAIT)
    }

    /// Like [`take`], for a lock that is held: it gives up after [`NO_WAIT`].
    fn take_held(path: &Path, owner: u64, boot: Option<BootKey>, kept: &mut Option<Kept>) -> Result<Option<PointerMark>, String> {
        PointerMark::hold(path, owner, boot, kept, NO_WAIT)
    }

    /// The server holds `down`: it keeps the lock, the desktop is turned away at once (its scroll
    /// drags with touches, its `pointer` is refused), and the server's next call reuses the lock.
    #[test]
    fn a_held_button_keeps_the_lock_and_turns_others_away() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-1");
        let path = dir.path().join("simee").join("pointer-mark");
        let (mut server, mut desktop) = (None, None);
        let mut mark = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        assert_eq!(mark.boot(), boot(1), "the call's boot, read once");
        mark.claim(SERVER, Press::during(Held::Nothing, true)).unwrap();
        server = mark.finish(down());
        assert!(server.is_some(), "a held button keeps the lock");
        assert!(lock_path(&path).is_file(), "the lock is its own file");
        // Read while another handle holds the lock: on Windows a locked file can't be read.
        assert_eq!(mark_at(&path).map(|m| m.press), Some(Press::Held));
        let started = Instant::now();
        assert!(take(&path, DESKTOP, boot(1), &mut desktop).unwrap().is_none(), "held elsewhere");
        assert!(started.elapsed() < FREE_WAIT / 2, "turned away without waiting out the wait");
        let mut up = take(&path, SERVER, boot(1), &mut server).unwrap().expect("the server's own lock");
        assert_eq!(up.boot(), boot(1), "the kept lock's boot");
        assert_eq!(up.last().map(|m| (m.owner, m.press)), Some((SERVER, Press::Held)));
        up.claim(SERVER, Press::during(down(), false));
        assert!(up.finish(Held::Nothing).is_none(), "`up`: the lock goes");
        let next = take(&path, DESKTOP, boot(1), &mut desktop).unwrap().expect("let go: the desktop may move");
        assert!(!next.last().is_some_and(Mover::left_down), "nothing left down");
    }

    /// A click (or drag) makes others wait for its lock, as a move does, instead of turning them
    /// away; once it ends, the lock goes with it.
    #[test]
    fn a_click_makes_others_wait() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-2");
        let path = dir.path().join("pointer-mark");
        let mut kept = None;
        let mut click = take(&path, SERVER, boot(1), &mut kept).unwrap().unwrap();
        click.claim(SERVER, Press::during(Held::Nothing, true));
        assert_eq!(mark_at(&path).map(|m| m.press), Some(Press::Pressing));
        let err = take_held(&path, DESKTOP, boot(1), &mut None).err().expect("waits, then times out");
        assert!(err.contains("moving this device's pointer"), "{err}");
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || PointerMark::hold(&path, DESKTOP, boot(1), &mut None, Duration::from_secs(10)).map(|m| m.is_some()))
        };
        sleep(Duration::from_millis(50));
        assert!(click.finish(Held::Nothing).is_none(), "nothing held: the lock goes");
        assert_eq!(waiter.join().unwrap(), Ok(true), "the waiting process takes the lock once the click ends");
        assert_eq!(mark_at(&path).map(|m| m.press), Some(Press::Up));
    }

    /// A failed call (`Lost`) doesn't keep others off: it lets go, and its mark says held, so the
    /// next process (this one too) lets go of the buttons before it homes.
    #[test]
    fn a_failed_call_lets_go_and_leaves_the_release_to_the_next() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-3");
        let path = dir.path().join("pointer-mark");
        let mut kept = None;
        let mut mark = take(&path, SERVER, boot(1), &mut kept).unwrap().unwrap();
        mark.claim(SERVER, Press::during(Held::Nothing, true));
        assert!(mark.finish(Held::Lost).is_none(), "a lost button doesn't keep the lock");
        let next = take(&path, DESKTOP, boot(1), &mut None).unwrap().expect("not refused");
        assert!(next.last().is_some_and(Mover::left_down), "the next process lets go first");
    }

    /// A child another thread spawns holds a copy of every open fd until it execs, the lock's
    /// included (#2849): a call that lets go unlocks, so that copy doesn't keep the lock and the
    /// next process isn't turned away as if a button were held. The copy is made here with `dup`,
    /// which shares the open file description as a fork does. (Unix: flock's description.)
    #[cfg(unix)]
    #[test]
    fn a_forked_copy_of_the_lock_does_not_outlive_letting_go() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-8");
        let path = dir.path().join("pointer-mark");
        // Lost: the mark says held, so a lock still held reads as held elsewhere.
        let mut mark = take(&path, SERVER, boot(1), &mut None).unwrap().unwrap();
        let child = mark.lock.try_clone().unwrap();
        mark.claim(SERVER, Press::during(Held::Nothing, true));
        assert!(mark.finish(Held::Lost).is_none());
        let next = take_held(&path, DESKTOP, boot(1), &mut None).unwrap().expect("a lost call let go");
        drop((next, child));
        // A kept lock let go: released at a new boot, or dropped by an idle worker.
        let mut mark = take(&path, SERVER, boot(1), &mut None).unwrap().unwrap();
        let child = mark.lock.try_clone().unwrap();
        mark.claim(SERVER, Press::Pressing);
        mark.finish(down()).unwrap().release();
        let next = take_held(&path, DESKTOP, boot(1), &mut None).unwrap().expect("a released lock let go");
        drop((next, child));
        let mut mark = take(&path, SERVER, boot(1), &mut None).unwrap().unwrap();
        let child = mark.lock.try_clone().unwrap();
        mark.claim(SERVER, Press::Pressing);
        drop(mark.finish(down()));
        let next = take_held(&path, DESKTOP, boot(1), &mut None).unwrap().expect("a dropped kept lock let go");
        drop((next, child));
        // A call that ends with nothing held, or is dropped mid-call.
        let mut mark = take(&path, SERVER, boot(1), &mut None).unwrap().unwrap();
        let child = mark.lock.try_clone().unwrap();
        mark.claim(SERVER, Press::Pressing);
        drop(mark);
        assert!(take_held(&path, DESKTOP, boot(1), &mut None).unwrap().is_some(), "a dropped call let go");
        drop(child);
    }

    /// A holder that exits (or crashes mid-click, or whose idle worker drops its lock) frees the
    /// pointer, and the next process, this one included, lets go of the buttons it left.
    #[test]
    fn a_dropped_holder_leaves_the_release_to_the_next() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-4");
        let path = dir.path().join("pointer-mark");
        let mut server = None;
        let mut mark = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        mark.claim(SERVER, Press::during(Held::Nothing, true));
        server = mark.finish(down());
        drop(server.take());
        let next = take(&path, SERVER, boot(1), &mut server).unwrap().expect("unlocked");
        assert!(next.last().is_some_and(Mover::left_down), "its own held mark: let go before homing");
        drop(next);
        let mut click = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        click.claim(SERVER, Press::Pressing);
        drop(click);
        let next = take(&path, DESKTOP, boot(1), &mut None).unwrap().expect("unlocked");
        assert!(next.last().is_some_and(Mover::left_down), "a click that never ended");
    }

    /// The kept lock lasts only for its boot: another process's reboot let the guest go of the
    /// button, so the holder's next call (any call that takes the mark) lets go of the lock and
    /// marks nothing held.
    #[test]
    fn a_new_boot_drops_the_kept_lock() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-5");
        let path = dir.path().join("pointer-mark");
        let mut server = None;
        let mut mark = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        mark.claim(SERVER, Press::Pressing);
        server = mark.finish(down());
        assert!(take(&path, DESKTOP, boot(2), &mut None).unwrap().is_none(), "still kept until the holder looks");
        Kept::drop_stale(&mut server, boot(1));
        assert!(server.is_some(), "the same boot keeps it");
        Kept::drop_stale(&mut server, boot(2));
        assert!(server.is_none(), "any call that sees the new boot lets go");
        assert!(take(&path, DESKTOP, boot(2), &mut None).unwrap().is_some_and(|m| !m.last().is_some_and(Mover::left_down)));
        let mut mark = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        mark.claim(SERVER, Press::Pressing);
        server = mark.finish(down());
        let next = take(&path, SERVER, boot(2), &mut server).unwrap().expect("the file's lock, taken again");
        assert!(next.last().is_some_and(|m| m.press == Press::Up), "let go: nothing held");
        drop(next);
        assert!(take(&path, DESKTOP, boot(2), &mut None).unwrap().is_some());
        let mut mark = take(&path, SERVER, boot(2), &mut server).unwrap().unwrap();
        mark.claim(SERVER, Press::Pressing);
        mark.finish(down()).unwrap().release();
        assert_eq!(mark_at(&path).map(|m| m.press), Some(Press::Up), "shutdown, erase and delete let go");
        assert!(take(&path, DESKTOP, boot(2), &mut None).unwrap().is_some());
    }

    /// `erase` removes the mark file: the kept lock guards nothing then, so the holder's next call
    /// takes the new file's lock like anyone else instead of moving with a stale one. (Unix: Windows
    /// doesn't remove an open file.)
    #[cfg(unix)]
    #[test]
    fn a_removed_mark_file_drops_the_kept_lock() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-6");
        let path = dir.path().join("simee").join("pointer-mark");
        let mut server = None;
        let mut mark = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        mark.claim(SERVER, Press::Pressing);
        server = mark.finish(down());
        std::fs::remove_dir_all(dir.path().join("simee")).unwrap();
        let desktop = take(&path, DESKTOP, boot(1), &mut None).unwrap().expect("a new file, unlocked");
        assert!(take_held(&path, SERVER, boot(1), &mut server).is_err(), "the holder waits for the new file's lock");
        assert!(server.is_none(), "the stale lock is gone");
        drop(desktop);
        assert!(take(&path, SERVER, boot(1), &mut server).unwrap().is_some());
    }

    /// The mark file alone removed (its lock file left): the kept lock guards nothing either, since
    /// the others read a mark it no longer writes. (Unix: Windows doesn't remove an open file.)
    #[cfg(unix)]
    #[test]
    fn a_removed_mark_text_drops_the_kept_lock() {
        let dir = sim_core::scratch::Scratch::new("sa-pointer-mark-7");
        let path = dir.path().join("pointer-mark");
        let mut server = None;
        let mut mark = take(&path, SERVER, boot(1), &mut server).unwrap().unwrap();
        mark.claim(SERVER, Press::Pressing);
        server = mark.finish(down());
        std::fs::remove_file(&path).unwrap();
        let next = take(&path, SERVER, boot(1), &mut server).unwrap().expect("the lock, let go and taken again");
        assert!(next.last().is_none(), "a new, empty mark");
        assert!(server.is_none(), "the stale lock is gone");
        drop(next);
        assert!(take(&path, DESKTOP, boot(1), &mut None).unwrap().is_some());
    }
}
