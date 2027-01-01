//! `touches` of `recording_export` (#6420): the frames sent to ffmpeg against the marks the player would draw,
//! and exports of the corpus through the host's ffmpeg (SKIP without one).

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use sim_core::color::{self, Color};
use sim_core::ffmpeg;
use sim_recording::playback::picture_at;
use sim_recording::recording::Screen;
use sim_recording::recording::events::Event;
use sim_recording::recording::touch::{self, Place, Screens, Style};

use super::corpus_tests::{Entry, corpus};
use super::decoder_tests::ffmpeg_with;
use super::export::Job;
use super::export_touches::{Over, Touches};
use super::export_webm::TEST_FFMPEG;
use super::read_tests::{Rig, event, ms, write_track};

const MS: u64 = 1_000_000;
/// The header of a frame ([`sim_core::raw_mkv::frame_header`]).
const HEADER: usize = 38;

/// The frames [`Touches::write`] sent: each with its time and its pixels.
fn frames(stream: &[u8], (width, height): (u32, u32)) -> Vec<(u32, Vec<u8>)> {
    let len = (width * height * 4) as usize;
    let rest = &stream[sim_core::raw_mkv::header(width, height).len()..];
    assert_eq!(rest.len() % (HEADER + len), 0);
    rest.chunks(HEADER + len).map(|f| (u32::from_be_bytes(f[21..25].try_into().unwrap()), f[HEADER..].to_vec())).collect()
}

/// A pixel, by its place in a `width` wide picture.
fn pixel(pixels: &[u8], width: u32, [x, y]: [f32; 2]) -> [u8; 4] {
    let at = (y as u32 * width + x as u32) as usize * 4;
    pixels[at..at + 4].try_into().unwrap()
}

#[test]
fn the_frames_sent_hold_the_marks_of_their_times() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let rows = [
        event(ms(1_000), "tap", json!({"x": 400, "y": 200})),
        event(ms(1_200), "type", json!({"text": "secret"})),
        event(ms(3_000), "swipe", json!({"x1": 100, "y1": 1500, "x2": 700, "y2": 300, "duration_ms": 300})),
        event(ms(3_100), "key", json!({"usage": 4})),
    ];
    write_track(&dir.join("events.jsonl"), &rows);
    let screen = Some(Screen { width: 800, height: 1600, scale: 2.0, extra: Default::default() });
    let manifest = rig
        .rec
        .store
        .update("pixel", &id, |m| {
            m.device.screen = screen;
            m.clone()
        })
        .unwrap();
    let style = Style { size: 0.2, color: [250, 120, 10], fade_ms: 400 };
    let out = dir.join("out.mp4");
    let job = Job { manifest: &manifest, dir: &dir, out: &out, range: None, reveal: false, replace: true, touches: Some(style) };
    let touches = Touches::of(&job).unwrap().unwrap();
    // The video begins half a second into the recording, at a quarter of the screen's size.
    let over = Over { size: (200, 400), pictures: Vec::new(), start_ns: 500 * MS, duration_ns: 5_000 * MS, color: Color::SCREEN };
    let mut warnings = Vec::new();
    assert!(touches.drawn_in(&over, &mut warnings) && warnings.is_empty(), "{warnings:?}");
    let mut stream = Vec::new();
    touches.write(&over, &mut stream).unwrap();
    let frames = frames(&stream, over.size);
    let times: Vec<u32> = frames.iter().map(|f| f.0).collect();
    assert_eq!((times[0], times[times.len() - 1]), (0, 4_999), "from the video's start to its end");
    assert!(times.is_sorted_by(|a, b| a < b), "{times:?}");

    let events: Vec<Event> = rows.iter().map(|r| serde_json::from_value(r.clone()).unwrap()).collect();
    let (gestures, place) = (touch::gestures(&events), Place { left: 0.0, top: 0.0, width: 200.0, scale: 0.25 });
    for (t_ms, pixels) in &frames {
        let marks = gestures.marks(&style, (i64::from(*t_ms) + 500) * ms(1));
        assert!(pixels.chunks(4).all(|p| p[..3] == style.color), "one color, so an edge blends to no other");
        let drawn = pixels.chunks(4).any(|p| p[3] > 0);
        assert_eq!(drawn, marks.iter().any(|m| m.alpha > 0.01), "{t_ms} ms");
        for mark in &marks {
            let [x, y] = place.at(mark.at);
            let radius = place.width * mark.size / 2.0;
            let [.., on_ring] = pixel(pixels, 200, [x, y - radius]);
            assert!((f32::from(on_ring) - mark.alpha * 255.0).abs() < 60.0, "{t_ms} ms: {on_ring} for {}", mark.alpha);
            if mark.trail.is_empty() {
                assert_eq!(pixel(pixels, 200, [x, y])[3], 0, "{t_ms} ms: a ring, not a disc");
            }
        }
    }
    // While a mark is there the frames are at 60 a second; while none is, the last blank one stands.
    let within = |from: u32, to: u32| times.iter().filter(|t| (from..to).contains(*t)).count();
    assert_eq!(times[1], 500, "the tap's own millisecond");
    assert!((24..=26).contains(&within(500, 900)), "{times:?}");
    assert_eq!((within(900, 901), within(901, 2_500)), (1, 0), "faded");
    assert!((42..=44).contains(&within(2_500, 3_200)), "{times:?}");
    assert_eq!(within(3_201, 4_999), 0);
}

#[test]
fn a_finger_that_never_lifts_ends_with_the_video() {
    let rig = Rig::new();
    let (id, dir) = rig.make();
    let hold = |i: i64| event(ms(100 + i), "tap", json!({"x": 1, "y": 1, "hold_ms": 1e15}));
    write_track(&dir.join("events.jsonl"), &(0..200).map(hold).collect::<Vec<_>>());
    let screen = Some(Screen { width: 8, height: 8, scale: 1.0, extra: Default::default() });
    let manifest = rig
        .rec
        .store
        .update("pixel", &id, |m| {
            m.device.screen = screen;
            m.clone()
        })
        .unwrap();
    let out = dir.join("out.mp4");
    let job = Job { manifest: &manifest, dir: &dir, out: &out, range: None, reveal: false, replace: true, touches: Some(Style::default()) };
    let over = Over { size: (8, 8), pictures: Vec::new(), start_ns: 0, duration_ns: 60_000 * MS, color: Color::SCREEN };
    let mut stream = Vec::new();
    Touches::of(&job).unwrap().unwrap().write(&over, &mut stream).unwrap();
    let times: Vec<u32> = frames(&stream, over.size).into_iter().map(|f| f.0).collect();
    // One for each finger that comes down, and the last: between them nothing changes.
    assert!(times.len() <= 202 && times.last() == Some(&59_999), "{} frames", times.len());
}

fn export(rig: &Rig, id: &str, format: &str, out: &Path, extra: Value) -> Result<Value, String> {
    let mut p = json!({"id": id, "format": format, "path": out.to_str().unwrap()});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    rig.call("recording_export", p)
}

fn without_ffmpeg() {
    TEST_FFMPEG.with(|f| *f.borrow_mut() = Some(ffmpeg::Status::Missing { why: "none here".into() }));
}

fn named<'a>(all: &'a [Entry], name: &str) -> &'a Entry {
    all.iter().find(|e| e.name == name).unwrap()
}

/// What `touches` can't be drawn for is exported as it would be without, and says why.
#[test]
fn a_recording_with_nothing_to_draw_is_copied_as_ever() {
    without_ffmpeg();
    let (rig, all) = corpus();
    let Entry { dir, m, .. } = named(&all, "segments");
    // Silent, so that the copy needs no ffmpeg.
    std::fs::remove_dir_all(dir.join("audio")).ok();
    let (plain, asked) = (rig.root.join("plain.mp4"), rig.root.join("asked.mp4"));
    export(&rig, &m.id, "mp4", &plain, json!({})).unwrap();
    let same = |r: &Value, why: &str| {
        assert_eq!(r["copied"], true, "{r}");
        assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with(why)), "{r}");
        assert_eq!(std::fs::read(&plain).unwrap(), std::fs::read(&asked).unwrap());
    };
    // Off is not asked for.
    let off = export(&rig, &m.id, "mp4", &asked, json!({"touches": false})).unwrap();
    same(&off, "video_unredacted");
    assert_eq!(off["warnings"].as_array().unwrap().len(), 1, "{off}");

    let needs = export(&rig, &m.id, "mp4", &asked, json!({"touches": true})).unwrap_err();
    assert!(needs.starts_with("unsupported") && needs.contains("touches") && needs.contains("none here"), "{needs}");

    // A screen nobody noted, under a video that was scaled.
    std::fs::write(dir.join("manifest.lock"), "").unwrap();
    let bare = |m: &mut sim_recording::recording::Manifest| (m.device.screen, m.device.displays) = (None, Vec::new());
    rig.rec.store.update(&m.device.id, &m.id, bare).unwrap();
    same(&export(&rig, &m.id, "mp4", &asked, json!({"touches": true})).unwrap(), "touches_unplaced");

    let typed = [event(ms(500), "type", json!({"text": "hello"})), event(ms(600), "key", json!({"usage": 4}))];
    std::fs::remove_file(dir.join("events.jsonl")).unwrap();
    write_track(&dir.join("events.jsonl"), &typed);
    same(&export(&rig, &m.id, "mp4", &asked, json!({"touches": true})).unwrap(), "touches_none");
}

#[test]
fn touches_are_for_a_video_and_checked() {
    let (rig, all) = corpus();
    let id = &named(&all, "segments").m.id;
    let out = rig.root.join("out");
    let har = export(&rig, id, "har", &out, json!({"touches": true})).unwrap_err();
    assert!(har.contains("`mp4` or `webm`"), "{har}");
    assert!(export(&rig, id, "har", &out, json!({"touches": false})).is_ok());
    for (bad, why) in [(json!({"size": 2}), "touches.size"), (json!({"hue": "#fff"}), "unknown key"), (json!("yes"), "touches: true")] {
        let e = export(&rig, id, "mp4", &rig.root.join("bad.mp4"), json!({"touches": bad})).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
}

/// The frame of `file` shown `t_ms` after its start, as RGBA.
fn shown(ffmpeg: &Path, file: &Path, t_ms: u64) -> Vec<u8> {
    let filter = format!("trim=end={}.{:03},format=rgba", t_ms / 1000, t_ms % 1000);
    let mut c = Command::new(ffmpeg);
    c.args(["-v", "error", "-i", file.to_str().unwrap(), "-vf", &filter, "-update", "1", "-fps_mode", "passthrough"]);
    let out = c.args(["-f", "rawvideo", "pipe:1"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    out.stdout
}

/// A mark has its own color in a video of any matrix and range, and the video under none keeps its own.
#[test]
fn a_mark_keeps_its_color_in_the_videos() {
    let Some(ffmpeg) = ffmpeg_with("libx264") else { return };
    let full = Color { range: color::Range::Full, ..Color::SCREEN };
    let old = Color { matrix: color::Matrix::Bt601, ..Color::SCREEN };
    for video in [Color::SCREEN, full, old] {
        // The left half under a mark, the right half the video's own.
        let filter = format!("{};[v]{}[o]", super::export_touches::filter(1, video), video.ffmpeg_to_rgba());
        // Straight to the video's format: a step between two is a conversion to limited range in older ffmpegs.
        let under = format!("color=0xc83c28:s=64x64:r=10:d=0.5,format=rgba,{}", video.ffmpeg_from_rgba().replace("yuva420p", "yuv420p"));
        let marks = "color=0x00c864:s=64x64:r=10:d=0.5,format=rgba,geq=r='r(X,Y)':g='g(X,Y)':b='b(X,Y)':a='255*lt(X,32)'";
        let mut c = std::process::Command::new(&ffmpeg);
        c.args(["-v", "error", "-f", "lavfi", "-i", &under, "-f", "lavfi", "-i", marks, "-filter_complex", &filter]);
        let out = c.args(["-map", "[o]", "-frames:v", "1", "-f", "rawvideo", "pipe:1"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        for (at, color) in [([8.0, 32.0], [0, 200, 100]), ([56.0, 32.0], [200, 60, 40])] {
            let shown = pixel(&out.stdout, 64, at);
            let near = shown.iter().zip(color).all(|(a, b): (&u8, i32)| (i32::from(*a) - b).abs() <= 3);
            assert!(near, "{video:?}: {shown:?} for {color:?}");
        }
    }
}

/// The corpus through ffmpeg, in each form a recording's video has: the tap's ring and the swipe's are in the
/// export where the model has them, and nowhere else a frame differs from the export without them.
#[test]
fn an_export_shows_each_touch_where_and_when_it_was() {
    let (Some(ffmpeg), Some(_)) = (ffmpeg_with("libx264"), ffmpeg_with("libvpx-vp9")) else { return };
    let (rig, all) = corpus();
    // Green on a ring as wide as half the picture, which the small frames of the corpus show.
    let look = json!({"size": 0.5, "color": "#00ff00", "fade_ms": 300});
    let style = Style::parse(&look).unwrap().unwrap();
    for (name, format) in [("segments", "mp4"), ("webm", "mp4"), ("webm", "webm"), ("fold-duo-segments", "mp4"), ("fold-duo", "webm")] {
        let Entry { dir, m, .. } = named(&all, name);
        let before = std::fs::read(dir.join("manifest.json")).unwrap();
        let (plain, marked) = (rig.root.join(format!("plain.{format}")), rig.root.join(format!("marked.{format}")));
        export(&rig, &m.id, format, &plain, json!({})).unwrap();
        let r = export(&rig, &m.id, format, &marked, json!({"touches": look})).unwrap();
        assert_eq!((r["copied"].as_bool(), r["redacted"].as_bool()), (Some(false), Some(false)), "{name}: {r}");
        assert_eq!(r["warnings"].as_array().unwrap().len(), 1, "{name}: {r}");
        assert_eq!(std::fs::read(dir.join("manifest.json")).unwrap(), before, "{name}: the recording is as it was");

        let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let events: Vec<Event> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let gestures = touch::gestures(&events);
        assert!(gestures.len() >= if name.starts_with("fold") { 4 } else { 1 }, "{name}: its taps, and a fold's swipe and drag");
        let segments = name.contains("segments");
        let (pictures, size) = if segments {
            let layout = super::transcode::Layout::of(dir, m);
            let first = sim_recording::playback::segment_pictures(dir, m).unwrap();
            let size = layout.fit.unwrap_or_else(|| first.first().map_or((0, 0), |p| (p.width, p.height)));
            (layout.placed(), size)
        } else {
            let video = m.video.as_ref().unwrap();
            (video.pictures.clone(), (video.width, video.height))
        };
        let size = if size.0 == 0 { (m.video.as_ref().unwrap().width, m.video.as_ref().unwrap().height) } else { size };
        let start_ms = r["start_ns"].as_u64().unwrap() / MS;
        for g in gestures.as_slice() {
            // A moment into the fade, when the ring is still most of itself.
            let t_ms = (u64::try_from(g.t_ns + g.d_ns).unwrap() / MS) + 60 - start_ms;
            let t_ns = (t_ms + start_ms) * MS;
            let mark = gestures.marks(&style, t_ns as i64).pop().unwrap();
            let place = Screens::of(m).place(picture_at(&pictures, t_ns), size).unwrap();
            let [x, y] = place.at(mark.at);
            let (with, without) = (shown(&ffmpeg, &marked, t_ms + 17), shown(&ffmpeg, &plain, t_ms + 17));
            let len = (size.0 * size.1 * 4) as usize;
            let (with, without) = (&with[with.len() - len..], &without[without.len() - len..]);
            let radius = place.width * mark.size / 2.0;
            // How much greener than red a point is, next to what the video has there.
            let green = |at: [f32; 2]| {
                let over = |p: [u8; 4]| i32::from(p[1]) - i32::from(p[0]);
                over(pixel(with, size.0, at)) - over(pixel(without, size.0, at))
            };
            let inside = |[px, py]: &[f32; 2]| *px >= place.left && *px < place.left + place.width && *py >= 0.0 && *py < size.1 as f32;
            let ring: Vec<i32> = (0..8)
                .map(|i| (i as f32 / 8.0 * std::f32::consts::TAU).sin_cos())
                .map(|(s, c)| [x + radius * c, y + radius * s])
                .filter(inside)
                .map(green)
                .collect();
            let mean = ring.iter().sum::<i32>() / i32::try_from(ring.len()).unwrap();
            assert!(mean > 40, "{name} {format}: {:?} at {t_ms} ms has no ring: {ring:?}", g.kind);
            let far = [if x > size.0 as f32 / 2.0 { 1.0 } else { size.0 as f32 - 2.0 }, 1.0];
            assert!(green(far).abs() < 40, "{name} {format}: {:?} at {t_ms} ms: the rest is the video", g.kind);
        }
    }
}
