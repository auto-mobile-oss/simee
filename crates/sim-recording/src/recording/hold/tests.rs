#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use sim_core::scratch::Scratch;

use super::*;
use crate::recording::files::Settled;
use crate::recording::queue::{Limits, admit};
use crate::recording::{Audio, Clock, Device, Manifest, Origin, OriginKind, State, Video, VideoState};

const DEV: &str = "pixel";
const HOUR: u64 = 3_600_000;
/// Long enough for a thread to get where it is going, short enough to wait for one that must not.
const A_MOMENT: Duration = Duration::from_millis(200);

struct Rec {
    _root: Scratch,
    store: RecordingStore,
    id: String,
    dir: PathBuf,
}

impl Rec {
    /// A recording being made, with two video segments and a sound segment.
    fn live(tag: &str) -> Rec {
        let root = Scratch::new(tag);
        let store = RecordingStore::new(root.path().join("recordings"));
        let device = Device { id: DEV.into(), name: DEV.into(), ..Device::default() };
        let origin = Origin { kind: OriginKind::RingSave, ..Origin::default() };
        let made = store.create(device, origin, Clock::start("CLOCK_MONOTONIC", 0, 1_795_000_000_000_000_000)).unwrap();
        let (id, dir) = (made.manifest.id, made.dir);
        for name in ["video/init.mp4", "video/seg-000000.m4s", "audio/seg-000000.pcm"] {
            fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
            fs::write(dir.join(name), [7; 3000]).unwrap();
        }
        let rec = Rec { _root: root, store, id, dir };
        rec.update(|m| {
            m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Video::default() });
            m.audio = Some(Audio { state: VideoState::Segments, codec: "pcm".into(), ..Audio::default() });
        });
        rec
    }

    /// One whose transcode has just committed: the WebM is there, and what it replaces still is.
    fn committed(tag: &str) -> Rec {
        let rec = Rec::live(tag);
        rec.stop();
        rec.commit();
        rec
    }

    fn update(&self, change: impl FnOnce(&mut Manifest)) {
        self.store.update(DEV, &self.id, change).unwrap();
    }

    fn stop(&self) {
        self.update(|m| m.state = State::Complete);
    }

    fn commit(&self) {
        fs::write(self.dir.join("video.webm"), [3; 500]).unwrap();
        self.update(|m| {
            m.video.as_mut().unwrap().state = VideoState::Webm;
            m.audio = Some(Audio::in_webm(m.audio.as_ref()));
        });
    }

    fn hold(&self) -> Hold {
        self.store.hold(DEV, &self.id, None, None).unwrap()
    }

    fn hold_at(&self, ttl_s: u64, now: u64) -> Hold {
        self.store.hold_at(DEV, &self.id, Some(ttl_s), None, now).unwrap()
    }

    fn has(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    fn has_both(&self) -> bool {
        self.has("video/seg-000000.m4s") && self.has("audio/seg-000000.pcm")
    }

    fn has_neither(&self) -> bool {
        !self.has("video") && !self.has("audio")
    }

    fn clear(&self) -> Cleared {
        self.store.clear_superseded(DEV, &self.id).unwrap()
    }

    /// The names in the recording's directory that begin with a dot.
    fn hidden(&self) -> Vec<String> {
        let names = fs::read_dir(&self.dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
        names.filter(|n| n.starts_with('.')).collect()
    }
}

/// #6298: what a WebM replaced stays while anybody holds the recording, and goes with the last hold.
#[test]
fn what_a_webm_replaced_goes_with_the_last_hold() {
    let rec = Rec::committed("hold-two");
    let (a, b) = (rec.hold(), rec.hold());
    assert_ne!(a.id, b.id);
    assert_eq!(rec.clear(), Cleared::Held);
    assert!(rec.has_both());
    assert!(rec.store.release(DEV, &rec.id, &a.id).unwrap());
    assert!(rec.has_both(), "the other client's hold stands");
    assert!(!rec.store.release(DEV, &rec.id, &a.id).unwrap(), "it was released before");
    assert!(rec.has_both());
    assert!(rec.store.release(DEV, &rec.id, &b.id).unwrap());
    assert!(rec.has_neither() && rec.has("video.webm"));
    assert_eq!((rec.hidden(), rec.has(HOLDS)), (vec![], false));
}

/// Without a hold a commit's removal is as it was.
#[test]
fn without_a_hold_the_removal_is_at_once() {
    let rec = Rec::committed("hold-none");
    assert!(rec.store.needs_sweep().unwrap());
    assert_eq!(rec.clear(), Cleared::Done);
    assert!(rec.has_neither() && rec.has("video.webm") && rec.hidden().is_empty());
    assert!(!rec.store.needs_sweep().unwrap());
}

/// A listing under a hold is whole without the segments, which a client that began with them still finds.
#[test]
fn a_held_recording_is_complete_by_its_webm() {
    let rec = Rec::live("hold-listing");
    rec.hold();
    rec.stop();
    assert_eq!(rec.store.settle(DEV, &rec.id).unwrap(), Settled::Done);
    rec.commit();
    assert_eq!(rec.clear(), Cleared::Held);
    assert_eq!(rec.store.settle(DEV, &rec.id).unwrap(), Settled::Done);
    let listing = rec.store.files(DEV, &rec.id).unwrap();
    let paths: Vec<&str> = listing.files.iter().map(|f| f.path.as_str()).collect();
    assert!(listing.complete, "{listing:#?}");
    assert_eq!(paths, ["video.webm", "manifest.json"]);
    assert_eq!(listing.superseded.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["audio/"]);
    assert!(listing.skipped.is_empty() && rec.has_both());
}

/// The race the locked removal closes: a hold asked for between the look at the holds and the removal waits,
/// and is granted on a recording that has only its WebM. It is never granted on segments that then go.
#[test]
fn a_hold_during_a_removal_waits_for_it() {
    let rec = Rec::committed("hold-race");
    let (granted, wait) = mpsc::channel();
    std::thread::scope(|s| {
        let at = |step| match step {
            Step::Unheld => {
                let (granted, rec) = (granted.clone(), &rec);
                s.spawn(move || {
                    rec.hold();
                    granted.send(rec.has("video") || rec.has("audio")).unwrap();
                });
                assert!(wait.recv_timeout(A_MOMENT).is_err(), "a hold was granted on files that are about to go");
                assert!(rec.has_both());
            }
            Step::Renamed => {}
        };
        assert_eq!(clear(&rec.dir, now_ms(), &at).unwrap(), Cleared::Done);
        assert!(!wait.recv_timeout(Duration::from_secs(20)).unwrap(), "it was granted and the segments were there");
    });
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active.len(), 1);
    assert!(rec.has("video.webm"));
}

/// Between the lock and the deleting the recording is already as it stays: a hold taken there isn't kept
/// waiting for the deleting, and sees nothing that goes.
#[test]
fn a_hold_after_the_rename_sees_only_the_webm() {
    let rec = Rec::committed("hold-renamed");
    let seen = std::cell::Cell::new(false);
    let at = |step| {
        if step == Step::Renamed {
            rec.hold();
            assert!(rec.has_neither());
            assert_eq!(rec.hidden().len(), 2);
            rec.store.settle(DEV, &rec.id).unwrap();
            let listing = rec.store.files(DEV, &rec.id).unwrap();
            assert!(listing.complete && listing.skipped.is_empty(), "{listing:#?}");
            assert_eq!(listing.files.len(), 2);
            seen.set(true);
        }
    };
    assert_eq!(clear(&rec.dir, now_ms(), &at).unwrap(), Cleared::Done);
    assert!(seen.get() && rec.hidden().is_empty());
}

/// A crash at either step leaves what the next sweep removes, and between them nothing that is listed.
#[test]
fn a_crash_in_a_removal_is_made_up_for_by_a_sweep() {
    for step in [Step::Unheld, Step::Renamed] {
        let rec = Rec::committed("hold-crash");
        let crash = |at| assert!(at != step, "crash");
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| clear(&rec.dir, now_ms(), &crash)));
        assert!(died.is_err());
        assert_eq!((rec.has_both(), rec.hidden().len()), if step == Step::Unheld { (true, 0) } else { (false, 2) });
        assert!(rec.store.needs_sweep().unwrap());
        rec.store.sweep().unwrap();
        assert!(rec.has_neither() && rec.hidden().is_empty(), "{step:?}");
        assert!(!rec.store.needs_sweep().unwrap());
    }
}

/// Holds, releases and sweeps at once: whatever is there when a hold is granted is there until its release.
#[test]
fn nothing_goes_from_under_a_hold() {
    let rec = Rec::committed("hold-many");
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                while !stop.load(Ordering::SeqCst) {
                    rec.store.sweep().unwrap();
                    rec.clear();
                }
            });
        }
        let clients: Vec<_> = (0..3)
            .map(|_| {
                s.spawn(|| {
                    for _ in 0..20 {
                        let hold = rec.hold();
                        let segments = rec.dir.join("video/seg-000000.m4s");
                        let there = segments.exists();
                        std::thread::sleep(Duration::from_millis(2));
                        assert!(!there || segments.exists(), "it went from under a hold");
                        // As a crash leaves them, for the next round. Under the hold, so that nobody takes them half made.
                        fs::create_dir_all(rec.dir.join("video")).unwrap();
                        fs::write(&segments, [7; 100]).unwrap();
                        assert!(rec.store.release(DEV, &rec.id, &hold.id).unwrap());
                    }
                })
            })
            .collect();
        let ended: Vec<_> = clients.into_iter().map(|c| c.join()).collect();
        stop.store(true, Ordering::SeqCst);
        assert!(ended.iter().all(Result::is_ok));
    });
    rec.store.sweep().unwrap();
    assert!(rec.has_neither() && rec.hidden().is_empty());
}

/// Only what the WebM really replaced goes: not the segments of one whose WebM is gone, not a sound that the
/// WebM is without, and nothing of a recording that keeps its segments.
#[test]
fn what_nothing_replaced_stays() {
    let rec = Rec::committed("hold-keeps");
    let webm = rec.dir.join("video.webm");
    fs::remove_file(&webm).unwrap();
    rec.clear();
    assert!(rec.has_both(), "they are all that is left of the video");
    fs::write(&webm, b"").unwrap();
    rec.clear();
    assert!(rec.has_both());

    fs::write(&webm, b"webm").unwrap();
    rec.update(|m| {
        m.audio = None;
        m.warnings.push("audio_kept:audio/index.jsonl: denied".into());
    });
    rec.clear();
    assert!(!rec.has("video") && rec.has("audio/seg-000000.pcm"));

    for state in [VideoState::Failed, VideoState::Segments, VideoState::Transcoding] {
        let rec = Rec::committed("hold-keeps");
        rec.update(|m| m.video.as_mut().unwrap().state = state);
        rec.clear();
        assert!(rec.has_both(), "{state:?}");
    }
}

/// #6298: a held recording isn't deleted or pruned, whichever comes first, and a forced delete still is.
#[test]
fn a_held_recording_is_neither_pruned_nor_deleted() {
    let rec = Rec::committed("hold-prune");
    rec.clear();
    let found = rec.store.prune_candidates(0).unwrap();
    assert_eq!(found.len(), 1);
    // Held after the scan, before the delete.
    let hold = rec.store.hold(DEV, &rec.id, None, Some("web player")).unwrap();
    assert!(rec.store.prune_these(found).unwrap().is_empty());
    assert!(rec.store.prune_candidates(0).unwrap().is_empty() && rec.store.prune(0).unwrap().is_empty());
    let refused = rec.store.delete(DEV, &rec.id).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ResourceBusy);
    let text = refused.to_string();
    assert!(!text.contains(&hold.id) && text.contains("by `web player` until 20") && text.contains(" UTC"), "{text}");
    assert!(rec.has("video.webm") && rec.has("manifest.json"));

    rec.store.release(DEV, &rec.id, &hold.id).unwrap();
    assert_eq!(rec.store.prune(0).unwrap().len(), 1);
    assert!(!rec.dir.exists());

    let rec = Rec::committed("hold-force");
    rec.hold();
    rec.store.delete_held(DEV, &rec.id).unwrap();
    assert!(!rec.dir.exists());
}

/// A hold asked for while a prune or a delete is at it is refused: the recording is gone, and stays gone.
#[test]
fn a_hold_that_waited_for_a_delete_is_refused() {
    let rec = Rec::committed("hold-deleted");
    let (asked, wait) = mpsc::channel();
    std::thread::scope(|s| {
        let gone = rec.store.delete_if(DEV, &rec.id, |_, _| {
            let (asked, rec) = (asked.clone(), &rec);
            s.spawn(move || asked.send(rec.store.hold(DEV, &rec.id, None, None)).unwrap());
            assert!(wait.recv_timeout(A_MOMENT).is_err(), "a hold was granted on a recording that is about to go");
            true
        });
        // The waiter may have the lock's file open, which keeps the directory on Windows only.
        assert!(gone.is_ok() || cfg!(windows));
        let refused = wait.recv_timeout(Duration::from_secs(20)).unwrap().unwrap_err();
        assert!(refused.kind() == io::ErrorKind::NotFound || cfg!(windows), "{refused}");
    });
    assert!(!rec.has(HOLDS) && !rec.has("manifest.json"));
}

/// A hold ends by itself, for every reader at once, and the next sweep takes what it kept.
#[test]
fn a_hold_ends_by_itself() {
    let rec = Rec::committed("hold-ends");
    let start = now_ms() - 2 * HOUR;
    let hold = rec.hold_at(DEFAULT_TTL_S, start);
    assert_eq!(hold.until_unix_ms(), Some(start + HOUR));
    let sweep = |now| {
        rec.store.sweep_at(now).unwrap();
        rec.has_both()
    };
    assert!(sweep(start + HOUR - 1));
    assert_eq!(rec.store.holds_at(DEV, &rec.id, start + HOUR - 1).unwrap().active.len(), 1);
    // Nothing has written it down yet.
    let holds = rec.store.holds_at(DEV, &rec.id, start + HOUR).unwrap();
    assert!(holds.active.is_empty());
    assert_eq!((holds.ended[0].id.as_str(), holds.ended[0].ended_unix_ms), (hold.id.as_str(), start + HOUR));
    assert!(rec.store.usage(None).unwrap()[0].holds.is_empty());
    assert!(rec.store.needs_sweep().unwrap());
    // What it kept may be enough: pruning begins with it, and the recording stays.
    let whole = rec.store.usage(None).unwrap()[0].bytes;
    assert!(rec.store.prune(whole - 5000).unwrap().is_empty());
    assert!(rec.has_neither() && rec.has("video.webm"));
    let late = rec.store.renew_hold(DEV, &rec.id, &hold.id, None, None).unwrap_err();
    assert!(late.to_string().contains("ended at 20"), "{late}");
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().ended.len(), 1, "said once");
}

/// A clock that was set back or forward: a hold lasts at most its own length from when it is looked at, and
/// one that ended doesn't come back.
#[test]
fn a_changed_clock_never_makes_a_hold_longer() {
    let rec = Rec::committed("hold-clock");
    let now = 1_800_000_000_000;
    rec.hold_at(3600, now);
    // Back by a day: it would go on for a day and an hour.
    let back = now - 24 * HOUR;
    assert!(has_leftovers(&rec.dir, back));
    rec.store.sweep_at(back).unwrap();
    assert!(rec.has_both());
    let active = rec.store.holds_at(DEV, &rec.id, back).unwrap().active;
    assert_eq!(active[0].until_unix_ms(), Some(back + HOUR));
    assert!(!has_leftovers(&rec.dir, back));
    rec.store.sweep_at(back + HOUR).unwrap();
    assert!(rec.has_neither());
    // And back once more.
    let holds = rec.store.holds_at(DEV, &rec.id, back - HOUR).unwrap();
    assert_eq!((holds.active.len(), holds.ended.len()), (0, 1));
    // Forward it ends early, like every wall time.
    rec.hold_at(3600, now);
    assert!(rec.store.holds_at(DEV, &rec.id, now + 30 * 24 * HOUR).unwrap().active.is_empty());
}

/// The time of a hold on a recording that is still being made counts from its end, however that comes.
#[test]
fn a_hold_on_a_running_take_counts_from_its_end() {
    // A file's time can be some milliseconds behind the clock.
    let before = now_ms() - 1000;
    for crashed in [false, true] {
        let rec = Rec::live("hold-live");
        // Two days into a take, it hasn't begun.
        let hold = rec.hold_at(3600, before - 48 * HOUR);
        assert_eq!((hold.start_unix_ms, hold.until_unix_ms()), (None, None));
        assert!(hold.to_string().ends_with("until 3600 s after the recording ends"), "{hold}");
        assert!(!rec.store.needs_sweep().unwrap());
        if crashed {
            assert_eq!(rec.store.recover(DEV).unwrap().partial, std::slice::from_ref(&rec.id));
        } else {
            rec.update(|m| m.state = State::Finalizing);
            assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active[0].start_unix_ms, None, "still being made");
            rec.stop();
        }
        let active = rec.store.holds(DEV, &rec.id).unwrap().active;
        assert_eq!(active[0].id, hold.id);
        assert!(active[0].until_unix_ms().unwrap() >= before + HOUR, "{active:?}");
        rec.commit();
        assert_eq!(rec.clear(), Cleared::Held);
        assert!(rec.has_both());
    }
    // A crash between the manifest that says so and the hold: the next look begins its time.
    let rec = Rec::committed("hold-live");
    let holds = Holds { active: vec![unknown("hold-1".into(), None)], ..Holds::default() };
    write(&rec.dir, &holds).unwrap();
    assert!(rec.store.needs_sweep().unwrap());
    rec.store.sweep_at(before).unwrap();
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active[0].start_unix_ms, Some(before));
}

#[test]
fn a_renewed_hold_starts_again() {
    let rec = Rec::committed("hold-renew");
    let now = now_ms();
    let hold = rec.store.hold_at(DEV, &rec.id, Some(60), Some("a"), now).unwrap();
    let renew = |ttl, label, at| rec.store.renew_hold_at(DEV, &rec.id, &hold.id, ttl, label, at);
    let renewed = renew(Some(120), None, now + 50_000).unwrap();
    assert_eq!((renewed.until_unix_ms(), renewed.label.as_deref()), (Some(now + 170_000), Some("a")));
    assert_eq!(renew(None, Some("b"), now + 60_000).unwrap().label.as_deref(), Some("b"));
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active.len(), 1);
    let unknown = rec.store.renew_hold(DEV, &rec.id, "hold-0", None, None).unwrap_err();
    assert!(unknown.to_string().contains("isn't one of this recording"), "{unknown}");
}

#[test]
fn lengths_labels_and_counts_have_limits() {
    let rec = Rec::committed("hold-limits");
    let hold = |ttl, label| rec.store.hold(DEV, &rec.id, ttl, label);
    let (longest, too_long) = ("é".repeat(64), "é".repeat(65));
    let refused = |r: io::Result<Hold>| assert_eq!(r.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    refused(hold(Some(0), None));
    refused(hold(Some(MAX_TTL_S + 1), None));
    refused(hold(Some(u64::MAX), None));
    refused(hold(None, Some("a\nb")));
    refused(hold(None, Some(&too_long)));
    assert!(!rec.has(HOLDS));
    assert_eq!(hold(None, Some("")).unwrap().label, None);
    assert_eq!(hold(None, None).unwrap().ttl_ms, HOUR);
    hold(Some(MAX_TTL_S), Some(&longest)).unwrap();
    for _ in 3..MAX_HOLDS {
        rec.hold();
    }
    refused(hold(None, None));
    // Those that ran out make room, and only the last of them are remembered.
    let later = now_ms() + 24 * HOUR;
    for _ in 0..5 {
        rec.hold_at(1, later);
        rec.hold_at(1, later + 2000);
    }
    let holds = read(&rec.dir).unwrap();
    assert!(holds.ended.len() == MAX_ENDED && holds.active.len() <= 2, "{holds:?}");
    let missing = rec.store.hold(DEV, "rec-none", None, None).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
}

/// A `hold.json` that can't be understood holds the recording, but not forever, and no link is followed.
#[test]
fn a_damaged_file_holds_for_as_long_as_a_hold_can_last() {
    let other = Scratch::new("hold-other");
    let target = other.path().join("theirs.json");
    fs::write(&target, b"{}").unwrap();
    for link in [false, true] {
        let rec = Rec::committed("hold-damaged");
        let path = rec.dir.join(HOLDS);
        if link {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &path).unwrap();
            #[cfg(not(unix))]
            continue;
        } else {
            fs::write(&path, b"{\"active\":[{\"id\"").unwrap();
        }
        assert_eq!(rec.store.holds(DEV, &rec.id).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(rec.store.usage(None).unwrap()[0].holds.len(), 1);
        assert!(rec.store.prune(0).unwrap().is_empty());
        assert!(rec.has_both());
        assert_eq!(rec.store.delete(DEV, &rec.id).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        let active = rec.store.holds(DEV, &rec.id).unwrap().active;
        assert_eq!(active.len(), 1);
        rec.store.sweep_at(now_ms() + MAX_TTL_S * 1000).unwrap();
        assert!(rec.has_neither());
    }
    assert_eq!(fs::read(&target).unwrap(), b"{}");
}

/// What a newer simee wrote beside a hold is still there after this one's change, and no file makes a hold
/// longer than one can be.
#[test]
fn fields_of_a_newer_simee_stay() {
    let rec = Rec::committed("hold-newer");
    let text =
        format!("{{\"new\":1,\"active\":[{{\"id\":\"hold-x\",\"ttl_ms\":{},\"start_unix_ms\":{},\"who\":\"me\"}}]}}", u64::MAX, now_ms());
    fs::write(rec.dir.join(HOLDS), text).unwrap();
    rec.hold();
    let holds = read(&rec.dir).unwrap();
    assert_eq!((holds.extra["new"].as_u64(), holds.active[0].extra["who"].as_str()), (Some(1), Some("me")));
    assert_eq!(holds.active[0].ttl_ms, MAX_TTL_S * 1000);
}

/// A disk with no room for a new `hold.json` still lets the last hold go, which is what makes room.
#[test]
fn the_last_hold_can_be_released_when_nothing_can_be_written() {
    let rec = Rec::committed("hold-full");
    rec.hold_at(1, now_ms() - HOUR);
    let hold = rec.hold();
    assert_eq!(read(&rec.dir).unwrap().ended.len(), 1);
    // `replace_file` can't make its temporary file.
    fs::create_dir(rec.dir.join(format!(".{HOLDS}.tmp"))).unwrap();
    assert!(rec.store.hold(DEV, &rec.id, None, None).is_err());
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active, std::slice::from_ref(&hold));
    assert!(rec.store.release(DEV, &rec.id, &hold.id).unwrap());
    assert!(rec.has_neither() && !rec.has(HOLDS));
}

/// Nor does one of several holds need room to go, and the file is whole at every moment of it.
#[test]
fn each_of_two_holds_can_be_released_when_nothing_can_be_written() {
    let rec = Rec::committed("hold-full-two");
    let a = rec.hold();
    let label = format!("\"id\":\"{}\"", a.id);
    let b = rec.store.hold(DEV, &rec.id, None, Some(&label)).unwrap();
    let release = |hold: &Hold| rec.store.release(DEV, &rec.id, &hold.id).unwrap();
    let before = fs::read(rec.dir.join(HOLDS)).unwrap();
    fs::create_dir(rec.dir.join(format!(".{HOLDS}.tmp"))).unwrap();
    assert!(release(&a));
    let after = fs::read(rec.dir.join(HOLDS)).unwrap();
    assert_eq!((before.len(), before.iter().zip(&after).filter(|(x, y)| x != y).count()), (after.len(), 1), "one byte, in place");
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active, std::slice::from_ref(&b));
    assert!(!release(&a), "it was released before");
    assert!(rec.store.renew_hold(DEV, &rec.id, &a.id, None, None).is_err());
    assert!(rec.has_both(), "the other client's hold stands");
    assert!(release(&b));
    assert!(rec.has_neither() && !rec.has(HOLDS));
}

/// With room again, the next change drops what was only marked.
#[test]
fn a_marked_release_is_dropped_by_the_next_write() {
    let rec = Rec::committed("hold-full-after");
    let (a, b) = (rec.hold(), rec.hold());
    mark(&rec.dir, &a.id, RELEASED).unwrap();
    let c = rec.hold();
    assert_eq!(rec.store.holds(DEV, &rec.id).unwrap().active, [b, c]);
    assert!(!fs::read_to_string(rec.dir.join(HOLDS)).unwrap().contains(&a.id[1..]));
    assert_eq!(mark(&rec.dir, &a.id, RELEASED).unwrap_err().kind(), io::ErrorKind::NotFound);
}

/// A hold that runs out while nothing can be written holds nothing back, whatever the clock does, and the file that
/// says so outlives the last release: the next look with room logs it and writes it down.
#[test]
fn a_hold_that_ran_out_on_a_full_disk_is_kept_until_it_is_logged() {
    let rec = Rec::committed("hold-full-over");
    let now = now_ms();
    let start = now - HOUR;
    let (a, b) = (rec.hold_at(60, start), rec.hold_at(24 * 3600, start));
    let tmp = rec.dir.join(format!(".{HOLDS}.tmp"));
    fs::create_dir(&tmp).unwrap();
    assert!(rec.store.release_at(DEV, &rec.id, &b.id, now).unwrap());
    assert!(rec.has_neither(), "the last live hold is gone");

    let (holds, unlogged) = read_all(&rec.dir).unwrap();
    assert_eq!((holds, unlogged), (Holds::default(), vec![a.clone()]));
    let said = rec.store.holds_at(DEV, &rec.id, now).unwrap();
    assert_eq!((said.active.len(), said.ended.len()), (0, 1));
    assert_eq!((&said.ended[0].id, said.ended[0].ended_unix_ms), (&a.id, start + 60_000));
    // Set back to before its end, the clock doesn't bring it back.
    assert!(active(&rec.dir, start + 1).is_empty());
    check_unheld(&rec.dir, false, start + 1).unwrap();
    let why = rec.store.renew_hold_at(DEV, &rec.id, &a.id, None, None, now).unwrap_err().to_string();
    assert!(why.contains("ended at"), "{why}");
    // A simee that doesn't know the mark reads the file, and finds the hold's time over.
    let old: Holds = serde_json::from_slice(&fs::read(rec.dir.join(HOLDS)).unwrap()).unwrap();
    assert!(old.active.iter().any(|h| h.id[1..] == a.id[1..] && h.is_over(now)));

    assert!(rec.store.needs_sweep().unwrap());
    fs::remove_dir(&tmp).unwrap();
    rec.store.sweep_at(now).unwrap();
    let (holds, unlogged) = read_all(&rec.dir).unwrap();
    assert_eq!((holds.active, holds.ended, unlogged), (vec![], said.ended, vec![]));
    assert!(!rec.store.needs_sweep().unwrap());
}

/// Where not even a byte can change in place, the last hold still goes, and the file with it.
#[cfg(unix)]
#[test]
fn the_last_hold_goes_where_nothing_can_be_written_in_place() {
    use std::os::unix::fs::PermissionsExt as _;
    let rec = Rec::committed("hold-full-stuck");
    let now = now_ms();
    rec.hold_at(60, now - HOUR);
    let last = rec.hold_at(24 * 3600, now - HOUR);
    fs::create_dir(rec.dir.join(format!(".{HOLDS}.tmp"))).unwrap();
    let path = rec.dir.join(HOLDS);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    // Root can write it all the same.
    let writable = private_file().write(true).open(&path).is_ok();
    assert!(rec.store.release_at(DEV, &rec.id, &last.id, now).unwrap());
    assert!(rec.has_neither());
    assert_eq!(rec.has(HOLDS), writable);
}

/// A damaged file that stays as it is counts from its last change, not from each look at it.
#[test]
fn a_damaged_file_that_cant_be_replaced_doesnt_hold_forever() {
    let (now, longest) = (now_ms(), MAX_TTL_S * 1000);
    for is_dir in [false, true] {
        let rec = Rec::committed("hold-stuck");
        let path = rec.dir.join(HOLDS);
        if is_dir {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, b"{").unwrap();
            fs::create_dir(rec.dir.join(format!(".{HOLDS}.tmp"))).unwrap();
        }
        // The second look is what began the 7 days again.
        for at in [now, now + longest - HOUR] {
            rec.store.sweep_at(at).unwrap();
            assert!(rec.has_both() && active(&rec.dir, at).len() == 1, "directory: {is_dir}");
        }
        let later = now + longest + HOUR;
        assert!(active(&rec.dir, later).is_empty(), "directory: {is_dir}");
        rec.store.sweep_at(later).unwrap();
        assert!(rec.has_neither(), "directory: {is_dir}");
    }
}

/// The same for a hold whose time begins with the recording's end, when that can't be written down.
#[test]
fn a_start_that_cant_be_written_isnt_a_new_one_at_every_look() {
    let rec = Rec::live("hold-start-stuck");
    rec.hold();
    fs::create_dir(rec.dir.join(format!(".{HOLDS}.tmp"))).unwrap();
    rec.stop();
    rec.commit();
    let now = now_ms();
    rec.store.sweep_at(now + HOUR / 2).unwrap();
    assert!(rec.has_both());
    rec.store.sweep_at(now + HOUR).unwrap();
    assert!(rec.has_neither());
}

/// A refused take says when holds are why there is no room, and doesn't blame them for more.
#[test]
fn a_full_quota_names_the_bytes_only_holds_keep() {
    let rec = Rec::committed("hold-quota");
    let limits = Limits { quota: 1, ..Limits::default() };
    let refusal = || admit(&rec.store.usage(None).unwrap(), &limits).unwrap_err();
    assert!(!refusal().contains("held"), "{}", refusal());
    let hold = rec.hold();
    let usage = rec.store.usage(None).unwrap().remove(0);
    assert_eq!((usage.held_bytes, usage.holds), (usage.bytes, vec![hold]));
    assert!(refusal().contains("because 1 recording is held for a copy"), "{}", refusal());
    assert!(refusal().ends_with("; delete a recording or raise SIMEE_RECORDINGS_QUOTA"));
    // One that is kept anyway: only what its WebM replaced.
    rec.update(|m| m.keep = true);
    assert_eq!(rec.store.usage(None).unwrap()[0].held_bytes, 9000);
    let live = Rec::live("hold-quota");
    live.hold();
    assert_eq!(live.store.usage(None).unwrap()[0].held_bytes, 0);
}
