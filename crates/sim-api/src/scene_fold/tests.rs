#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use sim_api_record::testing::Recording;
use sim_core::platform::Platform;
use sim_core::scratch::Scratch;

use super::*;

const S: u64 = 1_000_000_000;
const OUTER: [u8; 3] = [220, 30, 30];
const INNER: [u8; 3] = [30, 60, 220];

/// A copy of a recording of the committed corpus, for a test to change and read.
pub(crate) struct Copy {
    root: Scratch,
    pub m: Manifest,
}

impl Copy {
    pub fn new(name: &str) -> Copy {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for e in std::fs::read_dir(from).unwrap() {
                let (path, new) = (e.as_ref().unwrap().path(), to.join(e.unwrap().file_name()));
                // Not `fs::copy`: Bazel's files are read-only, and a test writes to the copy.
                if path.is_dir() { copy(&path, &new) } else { std::fs::write(new, std::fs::read(path).unwrap()).unwrap() }
            }
        }
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sim-recording/testdata/recordings/v1").join(name);
        let m = Manifest::parse(&std::fs::read(from.join("manifest.json")).unwrap()).unwrap();
        let c = Copy { root: Scratch::short("sa-fold"), m };
        copy(&from, &c.dir());
        c
    }

    pub fn dir(&self) -> PathBuf {
        self.root.join("recordings").join(&self.m.device.id).join(&self.m.id)
    }

    /// Changes the manifest, on disk too.
    pub fn change(&mut self, change: impl FnOnce(&mut Manifest)) {
        let before = self.dir();
        change(&mut self.m);
        std::fs::create_dir_all(self.dir().parent().unwrap()).unwrap();
        if before != self.dir() {
            std::fs::rename(before, self.dir()).unwrap();
        }
        std::fs::write(self.dir().join("manifest.json"), serde_json::to_vec(&self.m).unwrap()).unwrap();
    }

    pub fn rows(&self, rows: &str) {
        std::fs::write(self.dir().join("device_state.jsonl"), rows).unwrap();
    }

    pub fn body(&self) -> Arc<Body> {
        let id = if self.m.device.platform == Some(Platform::Ios) { "iPhone-Duo" } else { "pixel_fold" };
        sim_body::body::get(id).unwrap()
    }

    pub fn open(&self) -> Result<Option<Fold>, String> {
        Fold::open(&self.dir(), &self.m, &self.body())
    }

    /// Makes this thread's scene methods read this copy until the guard goes.
    pub fn serve(&self) -> Served {
        let target = crate::stream::Target {
            platform: self.m.device.platform.unwrap_or(Platform::Android),
            udid: self.m.device.id.clone(),
            name: self.m.device.id.clone(),
            state: sim_core::device::DeviceState::Booted,
            avd_dir: None,
            screen: None,
            set: None,
        };
        let media = Arc::new(crate::stream::HostMedia);
        let recording = Recording::new(&crate::record::HOST, self.root.join("recordings"), media, target);
        RECORDINGS.set(Some(recording));
        Served
    }

    /// A frame of a plain color for its screen, as `recording_frame` would give it: the last at or before `t`.
    fn plain(&self, t: u64) -> Frame {
        let pictures = if self.dir().join("video/index.jsonl").is_file() {
            segment_pictures(&self.dir(), &self.m).unwrap()
        } else {
            self.m.video.as_ref().unwrap().pictures.clone()
        };
        let p = picture_at(&pictures, t).unwrap();
        let [r, g, b] = if p.width < p.height { OUTER } else { INNER };
        Frame { width: p.width, height: p.height, rgba: [r, g, b, 255].repeat((p.width * p.height) as usize) }
    }
}

/// A decoder that gets each frame from `read`, by its time.
fn reads(mut read: impl FnMut(u64) -> Result<Frame, String>) -> impl FnMut(&FrameIndex, usize, usize, bool, Out<'_>) -> Result<(), String> {
    move |index, from, to, _, out| {
        for i in to.saturating_sub(SHOWN_BEFORE).max(from)..=to {
            out(i, read(index.times()[i])?);
        }
        Ok(())
    }
}

pub(crate) struct Served;

impl Drop for Served {
    fn drop(&mut self) {
        RECORDINGS.set(None);
    }
}

fn color(f: &Option<Arc<Frame>>) -> Option<[u8; 3]> {
    f.as_ref().map(|f| [f.rgba[0], f.rgba[1], f.rgba[2]])
}

/// The three fold recordings of the corpus: closed, opening, open and closing again, each glass with
/// its own picture and the hinge where the track has it.
#[test]
fn a_recorded_fold_has_its_angle_and_each_screens_picture() {
    for (name, swaps, angles) in [
        ("fold-duo", [1_966_333_333, 6_000_333_333], [(1_500_000_000, 45.0), (1_947_777_777, 85.3), (5_063_333_333, 84.3)]),
        ("fold-duo-segments", [1_966_655_555, 6_000_000_000], [(1_500_000_000, 45.0), (1_947_777_777, 85.3), (5_063_333_333, 84.3)]),
        ("fold-pixel", [1_400_333_333, 5_700_333_333], [(1_050_000_000, 4.5), (1_400_000_000, 36.0), (1_550_000_000, 49.5)]),
    ] {
        let c = Copy::new(name);
        let mut fold = c.open().unwrap().expect("a fold");
        let mut at = |t| fold.at(t, None, &mut reads(|t| Ok(c.plain(t)))).unwrap();
        for (t, want) in angles {
            let hinge = at(t).glasses.unwrap().hinge;
            assert!((hinge - want).abs() < 0.2, "{name} at {t}: {hinge}, not {want}");
        }
        let see = |s: Shown| (s.glasses.unwrap().live.display, color(&s.live), color(&s.other));
        assert_eq!(see(at(S / 2)), (Display::Outer, Some(OUTER), None), "{name}: the inner screen has shown nothing yet");
        // The WebM's frame times are whole milliseconds.
        assert_eq!(see(at(swaps[0] - 2_000_000)).0, Display::Outer, "{name}");
        assert_eq!(see(at(swaps[0] + 1_000_000)), (Display::Inner, Some(INNER), Some(OUTER)), "{name}");
        assert_eq!(see(at(4 * S - 1)), (Display::Inner, Some(INNER), Some(OUTER)), "{name}");
        assert_eq!(see(at(swaps[1] + 1_000_000)), (Display::Outer, Some(OUTER), Some(INNER)), "{name}");
        assert_eq!((at(0).glasses.unwrap().hinge, at(3_500_000_000).glasses.unwrap().hinge), (0.0, 180.0), "{name}");
    }
}

#[test]
fn a_callers_hinge_wins_and_the_pictures_stay_the_recordings() {
    let c = Copy::new("fold-pixel");
    let mut fold = c.open().unwrap().unwrap();
    let mut at = |script| fold.at(3 * S / 2, script, &mut reads(|t| Ok(c.plain(t)))).unwrap();
    let (own, asked) = (at(None), at(Some(120.0)));
    assert_eq!((own.glasses.unwrap().hinge, asked.glasses.unwrap().hinge), (45.0, 120.0));
    assert_eq!((color(&asked.live), color(&asked.other)), (Some(INNER), Some(OUTER)));
}

#[test]
fn a_device_that_couldnt_be_read_keeps_its_last_angle() {
    let c = Copy::new("fold-pixel");
    c.rows(concat!(
        "{\"t\":500000000}\n",
        "{\"t\":1000000000,\"angle\":20.0,\"moving\":true}\n",
        "{\"t\":2000000000,\"angle\":80.0,\"moving\":true}\n",
        "{\"t\":3000000000,\"unknown\":true}\n",
        "{\"t\":4000000000,\"screen\":\"off\"}\n",
        "{\"t\":5000000000,\"angle\":180.0,\"screen\":\"on\"}\n",
    ));
    let mut fold = c.open().unwrap().unwrap();
    let angles = [0, 500, 1_000, 1_500, 2_500, 3_500, 4_500, 5_500].map(|ms| fold.angle(ms * 1_000_000));
    let no_line = "80 and not a line to the gap, which has no angle";
    assert_eq!(angles, [None, None, Some(20.0), Some(50.0), Some(80.0), Some(80.0), Some(80.0), Some(180.0)], "{no_line}");
    let mut at = |t| fold.at(t, None, &mut reads(|t| Ok(c.plain(t)))).unwrap();
    assert_eq!(at(0).glasses.unwrap().hinge, 0.0, "nothing said yet: shut, as the outer screen rests");
    let gap = at(3 * S + S / 2);
    assert_eq!((color(&gap.live), color(&gap.other)), (Some(INNER), Some(OUTER)), "the pictures go on through a gap");
    let off = at(4 * S + S / 2);
    assert!(off.live.is_none() && off.other.is_none(), "the screen is off");
    assert_eq!(off.glasses.unwrap().hinge, 80.0);
}

#[test]
fn a_recording_without_the_track_or_the_pictures_has_no_fold() {
    let without = |change: &dyn Fn(&mut Manifest)| {
        let mut c = Copy::new("fold-duo");
        c.change(change);
        c.open().map(|f| f.is_some())
    };
    assert_eq!(without(&|_| {}), Ok(true));
    assert_eq!(without(&|m| m.tracks.device_state = None), Ok(false));
    assert_eq!(without(&|m| m.video.as_mut().unwrap().pictures.clear()), Ok(false));
    assert_eq!(without(&|m| m.video = None), Ok(false));
    let empty = Copy::new("fold-duo");
    empty.rows("");
    assert!(empty.open().unwrap().is_none());
    let phone = sim_body::body::get("pixel_9").unwrap();
    assert!(Fold::open(&empty.dir(), &Copy::new("fold-duo").m, &phone).unwrap().is_none(), "one screen");
    std::fs::remove_file(empty.dir().join("device_state.jsonl")).unwrap();
    assert!(empty.open().err().unwrap().contains("device_state.jsonl"));
}

/// Without names in `video.pictures` the picture's shape says the screen, where the recording doesn't
/// list the device's own; a shape that isn't one screen's says nothing.
#[test]
fn a_picture_without_a_name_is_told_by_its_shape_or_not_at_all() {
    let picture = |t_ns, (width, height), display: Option<&str>| Picture {
        t_ns,
        width,
        height,
        display: display.map(str::to_owned),
        ..Picture::default()
    };
    let listed = Copy::new("fold-duo").m.device.displays;
    let (outer, inner, square) = ((328, 480), (480, 336), (400, 400));
    let duo = sim_body::body::get("iPhone-Duo").unwrap();
    let is = |of: &[((u32, u32), Option<&str>)], displays: &[DeviceDisplay]| {
        let pictures: Vec<_> = (0..).zip(of).map(|(t, (size, name))| picture(t, *size, *name)).collect();
        screens(&pictures, displays, &duo).map(|s| s.into_iter().map(|(_, d)| d).collect::<Vec<_>>())
    };
    let both = Some(vec![Display::Outer, Display::Inner]);
    assert_eq!(is(&[(outer, None), (inner, None)], &[]), both);
    assert_eq!(is(&[(outer, Some("outer")), (inner, Some("inner"))], &listed), both);
    assert_eq!(is(&[(outer, Some("outer")), (square, Some("inner"))], &[]), both, "a name is taken as it is");
    assert_eq!(is(&[(outer, None), (square, None)], &[]), None, "neither screen's shape");
    assert_eq!(is(&[(outer, Some("outer")), (inner, None)], &listed), None, "it lists the screens and couldn't tell");
    assert_eq!(is(&[(outer, Some("rear"))], &[]), None, "a name from a newer simee");
    // The recording as a whole: drawn with its fold, or why not.
    let mut c = Copy::new("fold-pixel");
    let unnamed = |m: &mut Manifest| m.video.as_mut().unwrap().pictures.iter_mut().for_each(|p| p.display = None);
    c.change(unnamed);
    assert!(c.open().err().unwrap().contains("which of the two screens"));
    c.change(|m| m.device.displays.clear());
    let shown = c.open().unwrap().unwrap().at(5 * S / 2, None, &mut reads(|t| Ok(c.plain(t)))).unwrap();
    assert_eq!((color(&shown.live), color(&shown.other)), (Some(INNER), Some(OUTER)));
}

/// The screens go black as the Duo swaps them: each glass keeps what it showed before.
#[test]
fn blank_and_broken_frames_of_a_swap_give_way_to_the_one_before() {
    let c = Copy::new("fold-duo");
    let read = |t: u64| {
        let mut f = c.plain(t);
        match t {
            1_700_000_000..1_900_000_000 => f.rgba.fill(0),
            1_900_000_000..1_966_000_000 => return Err("a damaged frame".into()),
            _ => {}
        }
        Ok(f)
    };
    let mut fold = c.open().unwrap().unwrap();
    let shown = fold.at(5 * S / 2, None, &mut reads(read)).unwrap();
    assert_eq!(color(&shown.other), Some(OUTER), "neither black nor an error");
    let warning = fold.warning().expect("said");
    assert!(warning.contains("older picture") && warning.ends_with("a damaged frame"), "{warning}");
    // The next picture of the same time reads nothing.
    fold.at(5 * S / 2, None, &mut reads(|t| panic!("read again at {t}"))).unwrap();
    // A damaged frame that has to be shown is an error, as in any recording.
    let e = c.open().unwrap().unwrap().at(S / 2, None, &mut reads(|_| Err("damaged".into()))).err();
    assert_eq!(e.as_deref(), Some("damaged"));
    for fatal in ["unsupported: no decoder", CANCELED] {
        let mut asked = 0;
        let mut decode = |_: &FrameIndex, _: usize, _: usize, _: bool, _: Out<'_>| {
            asked += 1;
            Err(fatal.to_owned())
        };
        assert_eq!(c.open().unwrap().unwrap().at(2 * S, None, &mut decode).err().as_deref(), Some(fatal));
        assert_eq!(asked, 1, "no frame after the first is tried");
    }
}

/// A second and a half of black before the swap is decoded once, from its keyframes, whatever the number of
/// frames looked at; the frame shown is one of those, not decoded again.
#[test]
fn a_long_black_stretch_is_decoded_once() {
    let c = Copy::new("fold-duo");
    // The hinge moves from the start, so that each frame before the swap is looked at.
    c.rows("{\"t\":0,\"angle\":10.0,\"moving\":true}\n{\"t\":2000000000,\"angle\":90.0}\n");
    let mut fold = c.open().unwrap().unwrap();
    let black = 400_000_000..1_966_000_000;
    let mut read = reads(|t| {
        let mut f = c.plain(t);
        if black.contains(&t) {
            f.rgba.fill(0);
        }
        Ok(f)
    });
    let (mut decoded, mut restarts) = (Vec::new(), 0);
    let shown = fold
        .at(4 * S, None, &mut |index, from, to, fresh, out| {
            assert!(to - from <= SHOWN_BEFORE, "a caller can give up every few frames");
            decoded.extend(from..=to);
            restarts += usize::from(fresh);
            read(index, from, to, fresh, out)
        })
        .unwrap();
    assert_eq!((color(&shown.other), fold.warning()), (Some(OUTER), None));
    let swap = fold.index.times().partition_point(|t| *t < 1_966_000_000);
    let mut before: Vec<_> = decoded.into_iter().filter(|i| *i < swap).collect();
    let all = before.len();
    before.sort_unstable();
    before.dedup();
    assert_eq!((all, before.len()), (swap, swap), "each frame before the swap once");
    assert!(restarts <= 4, "{restarts} restarts for 2 GOPs before the swap and the live frame's");
}

/// A take goes through a posture change frame by frame, half of them black, and the decoder with it: no GOP
/// is decoded again for each of its frames.
#[test]
fn a_take_decodes_each_frame_of_a_posture_change_once() {
    let c = Copy::new("fold-duo");
    let moving = |s: u64| format!("{{\"t\":{},\"angle\":{}.0,\"moving\":true}}\n", s * S, s * 20);
    c.rows(&(0..7).map(moving).collect::<String>());
    for every in [1, 2] {
        let mut fold = c.open().unwrap().unwrap();
        let mut read = reads(|t| {
            let mut f = c.plain(t);
            if t % S > S / 2 {
                f.rgba.fill(0);
            }
            Ok(f)
        });
        let times = fold.index.times().to_vec();
        let mut decoded = 0;
        for t in times.iter().step_by(every) {
            let mut decode = |index: &FrameIndex, from: usize, to: usize, fresh: bool, out: Out<'_>| {
                decoded += to + 1 - from;
                read(index, from, to, fresh, out)
            };
            fold.at(*t, None, &mut decode).unwrap();
        }
        assert!(fold.blank.len() > times.len() / 2, "the change is looked through: {}", fold.blank.len());
        // At each of the two swaps a GOP may be gone back to.
        assert!(decoded <= times.len() + 60, "every {every}: {decoded} decodes for {} frames", times.len());
    }
}

/// A seek to the end of a GOP asks the caller on the way whether to go on.
#[test]
fn a_seek_can_be_given_up_on_the_way() {
    let c = Copy::new("fold-duo");
    c.rows("{\"t\":0,\"angle\":0.0}\n");
    let mut fold = c.open().unwrap().unwrap();
    let last = fold.index.gop(0).end - 1;
    let mut asked = 0;
    let mut decode = |_: &FrameIndex, from: usize, to: usize, _: bool, _: Out<'_>| {
        asked += 1;
        assert!(to < last && to - from <= SEEK, "{from}..={to}");
        if asked == 1 { Ok(()) } else { Err(CANCELED.to_owned()) }
    };
    // Only the first step: the second would reach the frame.
    let t = fold.index.times()[last];
    let mut stop = |index: &FrameIndex, from: usize, to: usize, fresh: bool, out: Out<'_>| {
        if to == last { Err(CANCELED.to_owned()) } else { decode(index, from, to, fresh, out) }
    };
    assert_eq!(fold.at(t, None, &mut stop).err().as_deref(), Some(CANCELED));
    assert_eq!(asked, 1, "a step before the one with the frame");
}

/// The transcode ends between the opening of the recording and its first picture: the segments are gone.
#[test]
fn a_transcode_that_ends_before_the_first_picture_is_followed() {
    if !decodes() {
        return;
    }
    let mut c = Copy::new("fold-duo-segments");
    let served = c.serve();
    let mut tape = Tape::open(&mut Session::default(), &c.m.id, &c.m.device.id, &c.body(), &mut Vec::new()).unwrap();
    let webm = Copy::new("fold-duo");
    std::fs::copy(webm.dir().join("video.webm"), c.dir().join("video.webm")).unwrap();
    c.change(|m| m.video = webm.m.video.clone());
    std::fs::remove_dir_all(c.dir().join("video")).unwrap();
    let shown = tape.fold_at(5 * S / 2, None, &|| false).unwrap().unwrap();
    let size = |f: &Option<Arc<Frame>>| f.as_ref().map(|f| (f.width, f.height));
    assert_eq!((size(&shown.live), size(&shown.other)), (Some((480, 336)), Some((328, 480))), "no bars");
    drop(served);
}

#[test]
fn a_caller_that_gives_up_ends_the_reading() {
    let c = Copy::new("fold-duo");
    let _served = c.serve();
    let mut tape = Tape::open(&mut Session::default(), &c.m.id, &c.m.device.id, &c.body(), &mut Vec::new()).unwrap();
    assert_eq!(tape.fold_at(2 * S, None, &|| true).unwrap().err().as_deref(), Some(CANCELED));
}

/// Whether the recording's video can be decoded here: a WebM and, without OpenH264, H.264 need the
/// host's ffmpeg (CI has it and sets `SIMEE_REQUIRE_FFMPEG`).
pub(crate) fn decodes() -> bool {
    let status = sim_core::ffmpeg::status();
    let found = status.require().is_ok();
    assert!(found || std::env::var_os("SIMEE_REQUIRE_FFMPEG").is_none(), "SIMEE_REQUIRE_FFMPEG is set and there is no ffmpeg");
    if !found {
        eprintln!("SKIP: no ffmpeg to decode the recording");
    }
    found
}

/// The frames are the ones `recording_frame` gives, bars cut off, in whichever order they are asked for.
#[test]
fn the_frames_are_recording_frames() {
    if !decodes() {
        return;
    }
    for name in ["fold-duo", "fold-duo-segments"] {
        let c = Copy::new(name);
        let _served = c.serve();
        let mut fold = c.open().unwrap().unwrap();
        let mut decoder = RecordingDecoder::open(&c.dir(), c.m.video.as_ref().unwrap(), host_codec()).unwrap();
        for i in [0, 29, 57, 58, 59, 117, 118, 177, 178, 60, 30] {
            let t = fold.index.times()[i];
            // A segment's line in the index is at its true time, up to a tick of its clock after its first frame's.
            let got = call(&mut Session::default(), "recording_frame", &json!({"id": c.m.id, "t_ns": t + 11_112})).unwrap();
            assert_eq!(got["t_ns"].as_u64(), Some(t), "{name}");
            let frame = fold.frame(i, &mut |index, from, to, fresh, out| decoder.decode(index, from, to, fresh, out)).unwrap();
            assert!(*frame == crate::scene_view::decode(&got).unwrap(), "{name}: frame {i}");
        }
    }
}

/// The transcode ends while a take reads the segments: the decoder goes over to the WebM, whose frames have bars.
#[test]
fn a_frame_read_after_the_transcode_ended_has_no_bars() {
    let c = Copy::new("fold-duo");
    let mut segments = c.m.video.as_ref().unwrap().pictures.clone();
    segments.iter_mut().for_each(|p| p.rect = None);
    for p in &c.m.video.as_ref().unwrap().pictures {
        let whole = Frame { width: 480, height: 480, rgba: vec![9; 480 * 480 * 4] };
        let cut = alone(&c.dir(), &segments, p.t_ns, whole);
        assert_eq!((cut.width, cut.height), (p.width, p.height));
    }
}
