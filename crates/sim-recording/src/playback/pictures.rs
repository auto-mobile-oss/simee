//! Which picture a recording's video shows when, `video.pictures` (#6295): a foldable's video goes from
//! one screen to the other, and a phone's picture turns with it.
//!
//! [`segment_pictures`] reads the sizes from the H.264 segments and works out the screens; the transcode
//! keeps the answer in the manifest, since the WebM has one size. A [`Picture::t_ns`] is its first frame's
//! time exactly as the file with the video gives it (a segment's `tfdt - tfdt_base_ns`, the WebM's
//! `pts + offset_ns`), so a frame belongs to the last picture at or before its own time: [`picture_at`].

use std::path::Path;

use super::{carry_init, child};
use crate::fmp4_read;
use crate::recording::device_state::{Display, Row};
use crate::recording::{DeviceDisplay, Manifest, Picture};

/// How long a screen may be said to show pictures of the other one's shape, each time they change: the
/// device's state is polled, so its rows can come this much after the picture.
const LATE_NS: u64 = 3_000_000_000;

/// A stretch of the video with one picture size.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    t_ns: u64,
    end_ns: u64,
    size: (u32, u32),
}

/// Whether two sizes are one screen's, scaled or turned: the encoder scales a screen to its longest side
/// and rounds the other one to an even number.
pub fn same_shape(a: (u32, u32), b: (u32, u32)) -> bool {
    let sides = |(w, h): (u32, u32)| (u64::from(w.max(h)), u64::from(w.min(h)));
    let ((long_a, short_a), (long_b, short_b)) = (sides(a), sides(b));
    (short_a * long_b).abs_diff(short_b * long_a) < 2 * (long_a + long_b)
}

/// The pictures of the recording in `dir` while its segments are there, with no `rect`: a segment holds the
/// picture alone. Empty when the size never changes and no screen is known.
pub fn segment_pictures(dir: &Path, manifest: &Manifest) -> Result<Vec<Picture>, String> {
    let runs = runs(dir, manifest)?;
    // A track that can't be read costs the screens' names, not the sizes.
    let states = super::read_device_states(dir, &manifest.tracks).ok().flatten();
    Ok(pictures(&runs, &manifest.device.displays, states.as_ref().map_or(&[], |s| s.rows())))
}

/// The stretches of one size in `video/`, by the init segments its index names.
fn runs(dir: &Path, manifest: &Manifest) -> Result<Vec<Run>, String> {
    let video = dir.join("video");
    let base_ns = manifest.video.as_ref().map_or(0, |v| v.tfdt_base_ns);
    let read = |name: &str| std::fs::read(child(&video, name)?).map_err(|e| format!("video/{name}: {e}"));
    let text = std::fs::read_to_string(video.join("index.jsonl")).map_err(|e| format!("video/index.jsonl: {e}"))?;
    let (mut runs, mut current): (Vec<Run>, _) = (Vec::new(), String::new());
    for line in text.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()) {
        let Some(seq) = line["seq"].as_u64() else { continue };
        let before = current.clone();
        let name = carry_init(&mut current, line["init"].as_str());
        if name != before {
            let init = fmp4_read::read_init(&read(name)?).map_err(|e| format!("video/{name}: {e}"))?;
            let size = (init.width, init.height);
            if size.0 == 0 || size.1 == 0 {
                return Err(format!("video/{name}: no picture size"));
            }
            if runs.last().is_none_or(|r| r.size != size) {
                let name = format!("seg-{seq:06}.m4s");
                let segment = fmp4_read::read_segment(&read(&name)?).map_err(|e| format!("video/{name}: {e}"))?;
                let t_ns = segment.time_ns(0, init.timescale, base_ns).ok_or_else(|| format!("video/{name}: no frame"))?;
                if let Some(last) = runs.last_mut() {
                    last.end_ns = t_ns;
                }
                runs.push(Run { t_ns, end_ns: t_ns, size });
            }
        }
        if let (Some(run), Some(end)) = (runs.last_mut(), line["end_ns"].as_u64()) {
            run.end_ns = run.end_ns.max(end);
        }
    }
    Ok(runs)
}

/// `runs` with the screen each shows.
///
/// The size says it, since a foldable's two screens have different shapes: by the screens' own pixels where
/// the manifest has them, else by which screen the device-state `rows` say showed for most of that
/// shape's time. The rows alone would be wrong around each change, as they can be late. What neither says
/// is left out.
fn pictures(runs: &[Run], displays: &[DeviceDisplay], rows: &[Row]) -> Vec<Picture> {
    struct Shape {
        size: (u32, u32),
        name: Option<String>,
        /// How long the rows say so.
        sure_ns: u64,
    }
    let mut shapes: Vec<Shape> = Vec::new();
    for run in runs {
        if shapes.iter().any(|s| same_shape(s.size, run.size)) {
            continue;
        }
        let mut fits = displays.iter().filter(|d| same_shape((d.width, d.height), run.size));
        let shape = if let (Some(only), None) = (fits.next(), fits.next()) {
            Shape { size: run.size, name: Some(only.name.clone()), sure_ns: u64::MAX }
        } else {
            let of_shape: Vec<&Run> = runs.iter().filter(|r| same_shape(r.size, run.size)).collect();
            let shown = |display| of_shape.iter().map(|r| shown_ns(rows, display, r)).sum::<u64>();
            let (outer, inner) = (shown(Display::Outer), shown(Display::Inner));
            let (name, most, other) = if outer > inner { ("outer", outer, inner) } else { ("inner", inner, outer) };
            let clear = most > other && other <= LATE_NS.saturating_mul(of_shape.len() as u64);
            Shape { size: run.size, name: clear.then(|| name.to_owned()), sure_ns: most }
        };
        shapes.push(shape);
    }
    // Two shapes aren't one screen: the one shown longer is it, the other's row never came.
    for i in 0..shapes.len() {
        let taken = shapes
            .iter()
            .enumerate()
            .any(|(k, s)| k != i && s.name.is_some() && s.name == shapes[i].name && (s.sure_ns, i) > (shapes[i].sure_ns, k));
        if taken {
            shapes[i].name = None;
        }
    }
    let pictures: Vec<Picture> = runs
        .iter()
        .map(|r| Picture {
            t_ns: r.t_ns,
            display: shapes.iter().find(|s| same_shape(s.size, r.size)).and_then(|s| s.name.clone()),
            width: r.size.0,
            height: r.size.1,
            ..Picture::default()
        })
        .collect();
    if pictures.len() == 1 && pictures[0].display.is_none() { Vec::new() } else { pictures }
}

/// How much of `run` the rows say `display` showed.
fn shown_ns(rows: &[Row], display: Display, run: &Run) -> u64 {
    let on_clock = |t: i64| u64::try_from(t).unwrap_or(0);
    // A run of one frame ends where it begins, and was still shown.
    let end = run.end_ns.max(run.t_ns + 1);
    let until = |i: usize| rows.get(i + 1).map_or(end, |next| on_clock(next.t).min(end));
    let showing = rows.iter().enumerate().filter(|(_, r)| r.state.display == Some(display));
    showing.map(|(i, r)| until(i).saturating_sub(on_clock(r.t).max(run.t_ns))).sum()
}

/// The picture the frame at `frame_t_ns` shows: the last one at or before it, the first for an earlier time.
pub fn picture_at(pictures: &[Picture], frame_t_ns: u64) -> Option<&Picture> {
    pictures.get(pictures.partition_point(|p| p.t_ns <= frame_t_ns).saturating_sub(1))
}

/// Which frame `display`'s glass has at `t_ns`: `None` when it hasn't shown one by then, `Some(None)` when it
/// is the screen in use (the frame at `t_ns`), and else `Some(Some(end))`: the last frame before `end`.
pub fn glass_at(pictures: &[Picture], display: &str, t_ns: u64) -> Option<Option<u64>> {
    let started = &pictures[..pictures.partition_point(|p| p.t_ns <= t_ns)];
    let last = started.iter().rposition(|p| p.display.as_deref() == Some(display))?;
    Some(started.get(last + 1).map(|next| next.t_ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::device_state::{DeviceStates, State};

    const OUTER: (u32, u32) = (596, 1280);
    const INNER: (u32, u32) = (1234, 1280);
    const S: u64 = 1_000_000_000;

    fn turned((w, h): (u32, u32)) -> (u32, u32) {
        (h, w)
    }

    /// Runs that follow one another, by their ends in tenths of a second.
    fn runs(of: &[(u64, (u32, u32))]) -> Vec<Run> {
        let mut t_ns = 0;
        let mut run = |&(end, size)| {
            let end_ns = end * S / 10;
            Run { t_ns: std::mem::replace(&mut t_ns, end_ns), end_ns, size }
        };
        of.iter().map(&mut run).collect()
    }

    fn rows(of: &[(u64, Option<Display>)]) -> Vec<Row> {
        let row = |&(t, display): &(u64, _)| Row { t: (t * S / 10) as i64, state: State { display, ..State::default() } };
        DeviceStates::new(of.iter().map(row).collect()).rows().to_vec()
    }

    fn names(pictures: &[Picture]) -> Vec<Option<&str>> {
        pictures.iter().map(|p| p.display.as_deref()).collect()
    }

    #[test]
    fn a_turned_or_scaled_picture_has_its_screens_shape_and_the_other_screens_hasnt() {
        assert!(same_shape(OUTER, turned(OUTER)) && same_shape((298, 640), OUTER) && same_shape((1080, 2316), OUTER));
        assert!(!same_shape(OUTER, INNER) && !same_shape(turned(OUTER), INNER));
        // The fold fixtures' two, eight pixels apart.
        assert!(!same_shape((328, 480), (480, 336)));
    }

    /// The rows come a second late, so for a second they name the other screen; the size still says it.
    #[test]
    fn each_picture_names_its_screen_though_the_devices_state_comes_late() {
        let runs = runs(&[(50, OUTER), (90, INNER), (120, turned(INNER)), (170, OUTER)]);
        let late = rows(&[(0, Some(Display::Outer)), (60, Some(Display::Inner)), (130, Some(Display::Outer))]);
        let got = pictures(&runs, &[], &late);
        assert_eq!(names(&got), [Some("outer"), Some("inner"), Some("inner"), Some("outer")]);
        assert_eq!((got[2].t_ns, got[2].width, got[2].height, &got[2].rect), (9 * S, 1280, 1234, &None));
    }

    #[test]
    fn the_screens_own_pixels_say_it_without_any_state() {
        let display = |name: &str, width, height| DeviceDisplay { name: name.into(), width, height, ..Default::default() };
        let displays = [display("outer", 1080, 2316), display("inner", 2076, 2152)];
        assert_eq!(names(&pictures(&runs(&[(50, turned(INNER)), (51, OUTER)]), &displays, &[])), [Some("inner"), Some("outer")]);
    }

    #[test]
    fn a_screen_that_isnt_known_is_left_out_not_guessed() {
        let fold = runs(&[(50, OUTER), (90, INNER)]);
        assert_eq!(names(&pictures(&fold, &[], &[])), [None, None], "sizes, and nothing says whose");
        // The recording ended before the row for the second screen came.
        assert_eq!(names(&pictures(&fold, &[], &rows(&[(0, Some(Display::Outer))]))), [Some("outer"), None]);
        for silent in [None, Some(Display::Both), Some(Display::Unknown)] {
            assert_eq!(names(&pictures(&fold, &[], &rows(&[(0, silent)]))), [None, None], "{silent:?}");
        }
        // One shape that both screens are said to have had for long: the size tells them apart no more.
        let both = rows(&[(0, Some(Display::Outer)), (100, Some(Display::Inner))]);
        assert_eq!(pictures(&runs(&[(180, OUTER)]), &[], &both), []);
    }

    #[test]
    fn one_picture_is_kept_only_when_its_screen_is_known_and_a_phones_turn_has_no_screen() {
        let outer = rows(&[(0, Some(Display::Outer))]);
        assert_eq!(names(&pictures(&runs(&[(50, OUTER)]), &[], &outer)), [Some("outer")]);
        assert_eq!(pictures(&runs(&[(50, OUTER)]), &[], &[]), []);
        let frame = [Run { t_ns: 7, end_ns: 7, size: OUTER }];
        assert_eq!(names(&pictures(&frame, &[], &outer)), [Some("outer")], "a take of one frame");
        let turns = pictures(&runs(&[(50, OUTER), (90, turned(OUTER))]), &[], &rows(&[(0, None)]));
        assert_eq!((names(&turns), turns[1].width), (vec![None, None], 1280));
    }

    #[test]
    fn a_glass_keeps_its_last_frame_while_the_other_one_shows() {
        let runs = runs(&[(50, OUTER), (90, INNER), (120, turned(INNER)), (170, OUTER)]);
        let all = pictures(&runs, &[], &rows(&[(0, Some(Display::Outer)), (50, Some(Display::Inner)), (120, Some(Display::Outer))]));
        assert_eq!(glass_at(&all, "outer", 4 * S), Some(None));
        assert_eq!(glass_at(&all, "outer", 5 * S), Some(Some(5 * S)), "from the other's first frame on");
        assert_eq!(glass_at(&all, "outer", 11 * S), Some(Some(5 * S)));
        assert_eq!(glass_at(&all, "outer", 12 * S), Some(None));
        assert_eq!(glass_at(&all, "inner", 5 * S - 1), None);
        assert_eq!((glass_at(&all, "inner", 10 * S), glass_at(&all, "inner", 15 * S)), (Some(None), Some(Some(12 * S))));
        let at = |t| picture_at(&all, t).map(|p| p.t_ns);
        assert_eq!((at(5 * S - 1), at(5 * S), at(99 * S)), (Some(0), Some(5 * S), Some(12 * S)));
        assert_eq!(picture_at(&all[1..], 0).map(|p| p.t_ns), Some(5 * S), "before the first: the first");
        assert_eq!(picture_at(&[], 0), None);
    }
}
