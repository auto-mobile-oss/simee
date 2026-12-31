//! Which picture a recording's video shows when, `video.pictures` (#6295): a foldable's video goes from
//! one screen to the other, and a phone's picture turns with it.
//!
//! [`segment_pictures`] reads the sizes from the H.264 segments and works out the screens; the transcode
//! keeps the answer in the manifest, since the WebM has one size. A [`Picture::t_ns`] is its first frame's
//! time exactly as the file with the video gives it (a segment's `tfdt - tfdt_base_ns`, the WebM's
//! `pts + offset_ns`), so a frame belongs to the last picture at or before its own time: [`picture_at`].

#[cfg(not(target_family = "wasm"))]
use std::path::Path;

#[cfg(not(target_family = "wasm"))]
use super::{carry_init, child, segments_base};
#[cfg(not(target_family = "wasm"))]
use crate::fmp4_read;
use crate::recording::Picture;
#[cfg(not(target_family = "wasm"))]
use crate::recording::device_state::{Display, Row};
#[cfg(not(target_family = "wasm"))]
use crate::recording::{DeviceDisplay, Manifest};

/// A stretch of the video with one picture size.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    t_ns: u64,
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
#[cfg(not(target_family = "wasm"))]
pub fn segment_pictures(dir: &Path, manifest: &Manifest) -> Result<Vec<Picture>, String> {
    let runs = runs(dir, manifest)?;
    // A track that can't be read costs the screens' names, not the sizes.
    let states = super::read_device_states(dir, &manifest.tracks).ok().flatten();
    // `screenrecord` fits whatever shows into the size it began with, so a stock take's shape is no screen's.
    let stock = manifest.video.as_ref().is_some_and(|v| v.extra.get("backend").and_then(|b| b.as_str()) == Some("stock"));
    let displays = if stock { &[] } else { manifest.device.displays.as_slice() };
    Ok(pictures(&runs, displays, states.as_ref().map_or(&[], |s| s.rows())))
}

/// The stretches of one size in `video/`, by the init segments its index names.
#[cfg(not(target_family = "wasm"))]
fn runs(dir: &Path, manifest: &Manifest) -> Result<Vec<Run>, String> {
    let video = dir.join("video");
    let mut base_ns = manifest.video.as_ref().map_or(0, |v| v.tfdt_base_ns);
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
                if runs.is_empty() {
                    base_ns = segments_base(base_ns, &segment, init.timescale, line["t_ns"].as_u64());
                }
                let t_ns = segment.time_ns(0, init.timescale, base_ns).ok_or_else(|| format!("video/{name}: no frame"))?;
                runs.push(Run { t_ns, size });
            }
        }
    }
    Ok(runs)
}

/// `runs` with the screen each shows, where that is certain: a wrong name is worse than none.
///
/// The one of the device's screens with the picture's shape, where the manifest has their pixels. Without
/// them the device-state `rows` name a video of one shape whose rows all say one screen. They can't name a
/// video that went from one screen to the other: a row can come seconds after the picture, or never.
#[cfg(not(target_family = "wasm"))]
fn pictures(runs: &[Run], displays: &[DeviceDisplay], rows: &[Row]) -> Vec<Picture> {
    let one_shape = runs.first().is_some_and(|first| runs.iter().all(|r| same_shape(r.size, first.size)));
    let in_rows = match rows.first().and_then(|r| r.state.display) {
        Some(d) if one_shape && rows.iter().all(|r| r.state.display == Some(d)) => match d {
            Display::Outer => Some("outer"),
            Display::Inner => Some("inner"),
            _ => None,
        },
        _ => None,
    };
    let name = |size| {
        if displays.is_empty() {
            return in_rows.map(str::to_owned);
        }
        let mut fits = displays.iter().filter(|d| same_shape((d.width, d.height), size));
        fits.next().filter(|_| fits.next().is_none()).map(|d| d.name.clone())
    };
    let picture = |r: &Run| Picture { t_ns: r.t_ns, display: name(r.size), width: r.size.0, height: r.size.1, ..Picture::default() };
    let pictures: Vec<Picture> = runs.iter().map(picture).collect();
    if pictures.len() == 1 && pictures[0].display.is_none() { Vec::new() } else { pictures }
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
        let mut run = |&(end, size)| Run { t_ns: std::mem::replace(&mut t_ns, end * S / 10), size };
        of.iter().map(&mut run).collect()
    }

    fn rows(of: &[(u64, Option<Display>)]) -> Vec<Row> {
        let row = |&(t, display): &(u64, _)| Row { t: (t * S / 10) as i64, state: State { display, ..State::default() } };
        DeviceStates::new(of.iter().map(row).collect()).rows().to_vec()
    }

    fn screens() -> Vec<DeviceDisplay> {
        let display = |name: &str, width, height| DeviceDisplay { name: name.into(), width, height, ..Default::default() };
        vec![display("outer", 1080, 2316), display("inner", 2076, 2152)]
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

    #[test]
    fn the_screens_own_pixels_say_it_without_any_state() {
        let late = rows(&[(0, Some(Display::Outer))]);
        let got = pictures(&runs(&[(50, turned(INNER)), (60, INNER), (61, OUTER)]), &screens(), &late);
        assert_eq!(names(&got), [Some("inner"), Some("inner"), Some("outer")]);
        assert_eq!((got[1].t_ns, got[1].width, got[1].height, &got[1].rect), (5 * S, 1234, 1280, &None));
        let twins = [screens(), screens()].concat();
        assert_eq!(names(&pictures(&runs(&[(5, OUTER), (9, INNER)]), &twins, &late)), [None, None], "two screens of that shape");
    }

    #[test]
    fn a_screen_that_isnt_known_is_left_out_not_guessed() {
        let fold = runs(&[(50, OUTER), (90, INNER)]);
        assert_eq!(names(&pictures(&fold, &[], &[])), [None, None], "sizes, and nothing says whose");
        let (outer, inner) = (Some(Display::Outer), Some(Display::Inner));
        // Closed for 1 s, open for 2 s, and stopped before the row for the second screen came.
        assert_eq!(names(&pictures(&runs(&[(10, OUTER), (30, INNER)]), &[], &rows(&[(0, outer)]))), [None, None]);
        // Closed, open and closed for a second each, and each row a second late.
        let late = rows(&[(0, outer), (20, inner), (30, outer)]);
        assert_eq!(names(&pictures(&runs(&[(10, OUTER), (20, INNER), (30, OUTER)]), &[], &late)), [None, None, None]);
        for silent in [None, Some(Display::Both), Some(Display::Unknown)] {
            assert_eq!(pictures(&runs(&[(50, OUTER)]), &[], &rows(&[(0, silent)])), [], "{silent:?}");
            assert_eq!(pictures(&runs(&[(50, OUTER)]), &[], &rows(&[(0, outer), (20, silent)])), [], "{silent:?} on the way");
        }
        // One shape that both screens are said to have.
        assert_eq!(pictures(&runs(&[(180, OUTER)]), &[], &rows(&[(0, outer), (100, inner)])), []);
    }

    #[test]
    fn one_picture_is_kept_only_when_its_screen_is_known_and_a_phones_turn_has_no_screen() {
        let outer = rows(&[(0, Some(Display::Outer))]);
        assert_eq!(names(&pictures(&runs(&[(50, OUTER)]), &[], &outer)), [Some("outer")]);
        assert_eq!(pictures(&runs(&[(50, OUTER)]), &[], &[]), []);
        let turned_outer = pictures(&runs(&[(50, OUTER), (90, turned(OUTER))]), &[], &outer);
        assert_eq!(names(&turned_outer), [Some("outer"), Some("outer")]);
        let turns = pictures(&runs(&[(50, OUTER), (90, turned(OUTER))]), &[], &rows(&[(0, None)]));
        assert_eq!((names(&turns), turns[1].width), (vec![None, None], 1280));
    }

    #[test]
    fn a_glass_keeps_its_last_frame_while_the_other_one_shows() {
        let runs = runs(&[(50, OUTER), (90, INNER), (120, turned(INNER)), (170, OUTER)]);
        let all = pictures(&runs, &screens(), &[]);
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
