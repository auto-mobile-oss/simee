//! How content moved in two recordings of the same steps (`recording_motion`, #6418). Pure: `sim-api-record` decodes
//! the frames and reads the gestures.
//!
//! The UI reader can't see motion: a read of an iPhone's tree takes a good part of a second. So positions come from
//! the frames. Each is cut down to a [`Picture`]. What scrolls moves as one, so between two pictures the few motions
//! that explain most of what changed are found first, over the whole screen. Then each [`BANDS`]th of its height gets
//! the one its rows show. Added up from the moment a step's finger went down, they are the band's curve. Where a band
//! doesn't tell (it is blank, or holds the edge between a list and a bar), its curve is a range that holds every motion
//! it may have had: a guess would differ between two runs of one build.

use serde::Serialize;

/// Parts of the screen's height with a curve each.
pub const BANDS: usize = 12;
/// Parts of a row's width with a brightness each: enough to tell rows of text apart.
const COLUMNS: usize = 24;
/// Rows a picture is cut down to: about one a point on a phone.
pub const ROWS: usize = 840;
const BAND_ROWS: usize = ROWS / BANDS;
/// The curves' clock.
const STEP_MS: i64 = 8;
/// Mean difference per cell, of 255, below which two rows are the same one.
const SAME: f64 = 2.5;
/// The most one row counts for.
const ROW_MOST: f64 = 24.0;
/// The furthest content goes from one frame to the next: a little more than a keyboard is high.
const FURTHEST: i64 = ROWS as i64 * 2 / 5;
/// Places looked at cell by cell, the likeliest by the rows' brightness.
const LIKELY: usize = 16;
/// Motions told apart between two pictures: a list, a keyboard, one more.
const MOTIONS: usize = 3;
/// Difference of brightness in a row with something in it.
const INK: u8 = 12;
/// Rows that have to show a motion.
const SHOWN: usize = 6;
/// The part of the way content coasts after a finger let go by which two runs of one build differ: its speed is that of
/// the finger's last few milliseconds.
const COAST: f64 = 0.25;
/// The longest time between two frames in which the content may have been on its way: frames further apart are of a
/// screen that stood still until just before the second.
const GAP_MS: i64 = 100;
/// A difference has to last, or it is one late frame.
const LASTS_MS: i64 = 48;

/// A frame, cut down to brightness in [`ROWS`] rows of [`COLUMNS`].
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    /// On the recording's clock.
    pub t_ms: i64,
    cells: Vec<u8>,
    /// Each row's cells added up.
    bright: Vec<u16>,
}

impl Picture {
    /// From an RGBA frame, its green for brightness, one pixel in `every` of a row. `None` when it holds fewer pixels than
    /// it says.
    pub fn of_rgba(t_ms: i64, rgba: &[u8], width: usize, height: usize, every: usize) -> Option<Picture> {
        if width < COLUMNS * every || every == 0 || height == 0 || rgba.len() < width.checked_mul(height)?.checked_mul(4)? {
            return None;
        }
        let mut cells = vec![0u8; ROWS * COLUMNS];
        for r in 0..ROWS {
            let (from, to) = (r * height / ROWS, ((r + 1) * height / ROWS).max(r * height / ROWS + 1));
            for c in 0..COLUMNS {
                let (left, right) = (c * width / COLUMNS, (c + 1) * width / COLUMNS);
                let rows = (from..to).flat_map(|y| (left..right).step_by(every).map(move |x| (y * width + x) * 4 + 1));
                let (sum, n) = rows.fold((0u64, 0u64), |(s, n), i| (s + u64::from(rgba[i]), n + 1));
                cells[r * COLUMNS + c] = (sum / n.max(1)) as u8;
            }
        }
        let bright = cells.as_chunks::<COLUMNS>().0.iter().map(|r| r.iter().map(|c| u16::from(*c)).sum()).collect();
        Some(Picture { t_ms, cells, bright })
    }

    fn row(&self, r: usize) -> &[u8] {
        &self.cells[r * COLUMNS..(r + 1) * COLUMNS]
    }

    /// Whether a row has anything in it.
    fn inked(&self, r: usize) -> bool {
        let row = self.row(r);
        row.iter().max().zip(row.iter().min()).is_some_and(|(max, min)| max - min >= INK)
    }
}

/// Mean difference per cell.
fn apart(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
    sum as f64 / a.len().max(1) as f64
}

/// How much row `r` of `now` differs from the row it was if it went `by` rows down. `None`: that was off the screen.
fn row_apart(before: &Picture, now: &Picture, r: usize, by: i64) -> Option<f64> {
    let from = usize::try_from(r as i64 - by).ok().filter(|f| *f < ROWS)?;
    Some(apart(now.row(r), before.row(from)).min(ROW_MOST))
}

/// The motions since `before` in rows (up is negative), the one that explains most of what changed first. `None` when
/// nothing changed; none at all when something did that no motion explains. `guess` is how the content was going.
fn motions(before: &Picture, now: &Picture, guess: f64) -> Option<Vec<f64>> {
    let mut changed: Vec<(usize, f64)> =
        (0..ROWS).filter_map(|r| row_apart(before, now, r, 0).map(|w| (r, w))).filter(|(_, w)| *w >= SAME).collect();
    if changed.len() < 3 {
        return None;
    }
    let mut out = Vec::new();
    while out.len() < MOTIONS && changed.len() >= SHOWN {
        let total: f64 = changed.iter().map(|(_, w)| w).sum();
        // What a motion explains of the change, less what it gets wrong. Rows that repeat fit at many places: the one
        // nearest to how it was going wins a tie.
        let near = |by: i64| (by as f64 - guess).abs() * total * 0.0005;
        let gain = |w: f64, d: f64| (w - 2.0 * d).max(-w);
        let rough = |by: i64| -> f64 {
            let rows = changed.iter().filter_map(|(r, w)| {
                let from = usize::try_from(*r as i64 - by).ok().filter(|f| *f < ROWS)?;
                Some(gain(*w, f64::from(now.bright[*r].abs_diff(before.bright[from])) / COLUMNS as f64))
            });
            rows.sum::<f64>() - near(by)
        };
        let score = |by: i64| changed.iter().filter_map(|(r, w)| Some(gain(*w, row_apart(before, now, *r, by)?))).sum::<f64>();
        let mut likely: Vec<(i64, f64)> = (-FURTHEST..=FURTHEST).filter(|by| *by != 0).map(|by| (by, rough(by))).collect();
        likely.sort_by(|a, b| b.1.total_cmp(&a.1));
        let best =
            likely.iter().take(LIKELY).map(|(by, _)| (*by, score(*by))).max_by(|a, b| (a.1 - near(a.0)).total_cmp(&(b.1 - near(b.0))));
        let Some((by, v)) = best else { break };
        let explained = |r: usize, w: f64| row_apart(before, now, r, by).map(|d| d < w / 3.0);
        // Blank rows fit blank ones at any distance: those with something in them say whether it went there.
        let (mut shown, mut told) = (0usize, 0usize);
        for (r, w) in changed.iter().filter(|(r, _)| now.inked(*r)) {
            let Some(is) = explained(*r, *w) else { continue };
            told += 1;
            shown += usize::from(is);
        }
        // What moved also brought rows in at its edge that were nowhere before, as many as it went. They fit some other
        // text by chance, so a further motion has to show in more than those.
        let brought: f64 = out.iter().map(|m: &f64| m.abs()).sum();
        if v <= 0.0 || (shown as f64) < brought.max(SHOWN as f64) || shown * 2 < told {
            break;
        }
        out.push(by as f64 + between(-score(by - 1), -v, -score(by + 1)));
        changed.retain(|(r, w)| explained(*r, *w) != Some(true));
    }
    Some(out)
}

/// What a band did between two pictures: the motions it may have had, the likeliest first.
type May = Vec<f64>;

/// Each band's motion, of `found` ones or none.
fn bands(before: &Picture, now: &Picture, found: &[f64]) -> Vec<May> {
    let all: Vec<f64> = std::iter::once(0.0).chain(found.iter().copied()).collect();
    // A row shows a motion when no other comes near to explaining it. One that a motion would have brought in from off
    // the screen can't be held against that motion: it tells only when it has something in it that fits another well.
    let shows = |r: usize| -> Option<usize> {
        let d: Vec<Option<f64>> = all.iter().map(|m| row_apart(before, now, r, m.round() as i64)).collect();
        let (best, fits) = d.iter().enumerate().filter_map(|(m, d)| Some((m, (*d)?))).min_by(|a, b| a.1.total_cmp(&b.1))?;
        let next = d.iter().enumerate().filter(|(m, _)| *m != best).filter_map(|(_, d)| *d).fold(f64::MAX, f64::min);
        let sure = d.iter().all(Option::is_some) || (now.inked(r) && fits < SAME);
        (sure && next >= SAME * 2.0 && fits <= next / 2.0).then_some(best)
    };
    let told: Vec<Option<May>> = (0..BANDS)
        .map(|b| {
            let mut rows = vec![0usize; all.len()];
            (b * BAND_ROWS..(b + 1) * BAND_ROWS).filter_map(shows).for_each(|m| rows[m] += 1);
            let sum: usize = rows.iter().sum();
            let mut may: Vec<usize> = (0..all.len()).filter(|m| sum >= 3 && rows[*m] * 7 > sum).collect();
            may.sort_by_key(|m| std::cmp::Reverse(rows[*m]));
            (!may.is_empty()).then(|| may.into_iter().map(|m| all[m]).collect())
        })
        .collect();
    // A band that tells nothing is of what is around it.
    let side = |found: Option<&Option<May>>, last: bool| -> Option<f64> {
        let may = found?.as_ref()?;
        // The bands are top to bottom, the motions of one likeliest first: of two, either may reach here.
        if may.len() == 1 || !last { may.first().copied() } else { may.last().copied() }
    };
    (0..BANDS)
        .map(|b| {
            if let Some(may) = &told[b] {
                return may.clone();
            }
            let (above, below) = (told[..b].iter().rev().find(|t| t.is_some()), told[b + 1..].iter().find(|t| t.is_some()));
            let mut may: May =
                [side(above, false), side(above, true), side(below, false), side(below, true)].into_iter().flatten().collect();
            if above.is_none() || below.is_none() {
                may.push(0.0);
            }
            may.dedup();
            may
        })
        .collect()
}

/// The part of a row by which the best fit lies off a whole one: the low point of a parabola through three scores.
fn between(left: f64, mid: f64, right: f64) -> f64 {
    let bend = left - 2.0 * mid + right;
    if bend <= f64::EPSILON { 0.0 } else { ((left - right) / (2.0 * bend)).clamp(-0.5, 0.5) }
}

/// A finger's path: when, and how far down the screen it was (0 to 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// What was sent: `tap`, `swipe`, `touch`.
    pub what: String,
    pub t_ms: i64,
    pub until_ms: i64,
    pub path: Vec<(i64, f64)>,
}

/// One run: its frames in order, its gestures in order, the screen's height in points.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub pictures: Vec<Picture>,
    pub steps: Vec<Step>,
    pub height_pt: f64,
}

/// A band's way from the step's start, in points at every [`STEP_MS`]: the likeliest, and the range it was in.
#[derive(Clone, Debug, Default, PartialEq)]
struct Curve {
    at: Vec<f64>,
    low: Vec<f64>,
    high: Vec<f64>,
}

/// The curves of every band from `from_ms` for `len_ms`.
fn curves(run: &Run, from_ms: i64, len_ms: i64) -> Vec<Curve> {
    let n = (len_ms / STEP_MS).max(0) as usize + 1;
    let first = run.pictures.partition_point(|p| p.t_ms <= from_ms).saturating_sub(1);
    let pt = run.height_pt / ROWS as f64;
    let mut out = vec![Curve { at: vec![0.0; n], low: vec![0.0; n], high: vec![0.0; n] }; BANDS];
    let mut now_at = [(0.0f64, 0.0f64, 0.0f64); BANDS];
    let (mut anchor, mut went, mut slot) = (first, 0.0, 0usize);
    let fill = |out: &mut Vec<Curve>, now_at: &[(f64, f64, f64); BANDS], from: usize, to: usize| {
        for (c, (at, low, high)) in out.iter_mut().zip(now_at) {
            c.at[from..to].fill(at * pt);
            c.low[from..to].fill(low * pt);
            c.high[from..to].fill(high * pt);
        }
    };
    for (i, now) in run.pictures.iter().enumerate().skip(first + 1) {
        let at = ((now.t_ms - from_ms).max(0) as usize).div_ceil(STEP_MS as usize);
        if at >= n {
            break;
        }
        fill(&mut out, &now_at, slot, at);
        let since = slot.max(at.saturating_sub((GAP_MS / STEP_MS) as usize));
        slot = at;
        // Against the last picture that had changed: a crawl slower than a row a frame is seen once it adds up.
        let Some(found) = motions(&run.pictures[anchor], now, went) else { continue };
        // Less than a row each frame fits no motion until it adds up. What is still without one by then was redrawn.
        if found.is_empty() && now.t_ms - run.pictures[anchor].t_ms < GAP_MS {
            continue;
        }
        let may = if found.is_empty() { vec![vec![0.0]; BANDS] } else { bands(&run.pictures[anchor], now, &found) };
        for ((at, low, high), may) in now_at.iter_mut().zip(may) {
            *at += may.first().copied().unwrap_or(0.0);
            *low += may.iter().copied().fold(f64::MAX, f64::min).min(f64::MAX);
            *high += may.iter().copied().fold(f64::MIN, f64::max);
        }
        (anchor, went) = (i, found.first().copied().unwrap_or(0.0));
        // Somewhere between the last frame and this one it went there.
        for (c, (_, low, high)) in out.iter_mut().zip(&now_at) {
            c.low[since..at].iter_mut().for_each(|v| *v = v.min(low * pt));
            c.high[since..at].iter_mut().for_each(|v| *v = v.max(high * pt));
        }
    }
    fill(&mut out, &now_at, slot, n);
    out
}

/// What may differ between two runs of one build.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Tolerance {
    pub points: f64,
    pub ms: i64,
}

impl Default for Tolerance {
    fn default() -> Self {
        Tolerance { points: 12.0, ms: 50 }
    }
}

/// How a drag's content went with the finger. Points and milliseconds from the finger's start.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Drag {
    /// Until the content had gone 2 pt; `None` when it never did.
    pub first_moved_ms: Option<i64>,
    /// The most the content was from where the finger had taken it, past its start.
    pub off_finger_pt: f64,
    /// How far it had gone when the finger lifted, and in the end.
    pub at_lift_pt: f64,
    pub moved_pt: f64,
    /// From the lift until it came to rest.
    pub settled_ms: i64,
}

fn drag(step: &Step, curve: &Curve, height_pt: f64) -> Option<Drag> {
    let (first, last) = (step.path.first()?, step.path.last()?);
    if (last.1 - first.1).abs() * height_pt < 20.0 {
        return None;
    }
    let lift = lift(step).min(curve.at.len() - 1);
    let end = *curve.at.last()?;
    let moved = curve.at.iter().position(|v| v.abs() >= 2.0);
    let finger = |i: usize| {
        let t = step.t_ms + i as i64 * STEP_MS;
        let k = step.path.partition_point(|(at, _)| *at <= t).clamp(1, step.path.len() - 1);
        let ((t0, y0), (t1, y1)) = (step.path[k - 1], step.path[k]);
        let part = ((t - t0) as f64 / (t1 - t0).max(1) as f64).clamp(0.0, 1.0);
        (y0 + (y1 - y0) * part - first.1) * height_pt
    };
    // An app starts a drag some points late and keeps that distance: it is where the two first move together.
    let start = moved.map_or(0.0, |i| finger(i) - curve.at[i]);
    let off = moved.map_or(finger(lift).abs(), |i| (i..=lift.max(i)).map(|i| (finger(i) - start - curve.at[i]).abs()).fold(0.0, f64::max));
    let rest = curve.at.iter().rposition(|v| (v - end).abs() > 2.0).map_or(0, |i| i + 1);
    Some(Drag {
        first_moved_ms: moved.map(|i| i as i64 * STEP_MS),
        off_finger_pt: tenth(off),
        at_lift_pt: tenth(curve.at[lift]),
        moved_pt: tenth(end),
        settled_ms: (rest.saturating_sub(lift)) as i64 * STEP_MS,
    })
}

fn tenth(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// A step's motion that differs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Divergence {
    /// The part of the screen, in points from its top.
    pub top_pt: f64,
    pub bottom_pt: f64,
    /// From the step's start, or from where its motion began (`before_began_ms`, `after_began_ms`): where the runs first
    /// came apart, and where they were furthest.
    pub from_ms: i64,
    pub worst_ms: i64,
    pub before_pt: f64,
    pub after_pt: f64,
    /// `[ms, pt]` of the part in each run, a pair every 16 ms while it moves.
    pub before: Vec<(i64, f64)>,
    pub after: Vec<(i64, f64)>,
}

/// One step of both runs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Compared {
    /// From 1.
    pub step: usize,
    pub what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Drag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Drag>,
    /// Without a drag: from the tap until something on the screen moved, in each run. The two are compared from there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_began_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_began_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub divergence: Option<Divergence>,
    /// Where a divergence's times count from, on each recording's clock.
    #[serde(skip)]
    pub began_ms: (i64, i64),
}

/// How long after a step's end its motion is followed, at most: until the next one begins.
const AFTER_MS: i64 = 2_500;

/// Each step of two runs of the same steps, in order.
pub fn compare(before: &Run, after: &Run, t: Tolerance) -> Result<Vec<Compared>, String> {
    let names = |r: &Run| r.steps.iter().map(|s| s.what.clone()).collect::<Vec<_>>();
    if before.steps.is_empty() {
        return Err("the first recording has no gestures, so no steps to compare".into());
    }
    if names(before) != names(after) {
        let at =
            before.steps.iter().zip(&after.steps).position(|(a, b)| a.what != b.what).unwrap_or(before.steps.len().min(after.steps.len()));
        return Err(format!(
            "the recordings aren't of the same steps: {} gestures and {}, which differ from number {} on. Record the same plan twice",
            before.steps.len(),
            after.steps.len(),
            at + 1
        ));
    }
    if (before.height_pt - after.height_pt).abs() > 1.0 {
        return Err(format!("the recordings are of screens of different heights, {} and {} pt", before.height_pt, after.height_pt));
    }
    let length = |r: &Run, i: usize| {
        let s = &r.steps[i];
        let next = r.steps.get(i + 1).map_or(i64::MAX, |n| n.t_ms);
        (s.until_ms + AFTER_MS).min(next).min(r.pictures.last().map_or(s.t_ms, |p| p.t_ms.max(s.until_ms))) - s.t_ms
    };
    Ok((0..before.steps.len())
        .map(|i| {
            let (a, b) = (&before.steps[i], &after.steps[i]);
            let len = length(before, i).min(length(after, i)).max(0);
            let (mut ca, mut cb) = (curves(before, a.t_ms, len), curves(after, b.t_ms, len));
            let under = |s: &Step| ((s.path.first().map_or(0.5, |p| p.1) * BANDS as f64) as usize).min(BANDS - 1);
            let drags = (drag(a, &ca[under(a)], before.height_pt), drag(b, &cb[under(b)], after.height_pt));
            // What a tap sets going starts when the app gets to it, which between two runs of one build differs by more
            // than a frame or two (a keyboard's first time, a busy host). So its motion is compared from its start, and
            // when that was is told. Under a finger there is no such wait.
            let began = if drags.0.is_none() { (began(&ca), began(&cb)) } else { (None, None) };
            if let (Some(x), Some(y)) = began {
                (ca, cb) = (from(ca, x), from(cb, y));
            }
            let ms = |i: Option<usize>| i.map(|i| i as i64 * STEP_MS);
            Compared {
                step: i + 1,
                what: a.what.clone(),
                before: drags.0,
                after: drags.1,
                before_began_ms: ms(began.0),
                after_began_ms: ms(began.1),
                divergence: diverges(&ca, &cb, before.height_pt, t, (lift(a), lift(b))),
                began_ms: (a.t_ms + ms(began.0).unwrap_or(0), b.t_ms + ms(began.1).unwrap_or(0)),
            }
        })
        .collect())
}

/// Where the first of `bands` starts to move: the last moment all were where they began.
fn began(bands: &[Curve]) -> Option<usize> {
    bands.iter().filter_map(|c| c.at.iter().position(|v| v.abs() >= 2.0)).min().map(|i| i.saturating_sub(1))
}

/// `bands` from their `i`th moment on.
fn from(mut bands: Vec<Curve>, i: usize) -> Vec<Curve> {
    for c in &mut bands {
        [&mut c.at, &mut c.low, &mut c.high].into_iter().for_each(|v| drop(v.drain(..i.min(v.len()))));
    }
    bands
}

/// Where on a step's curve its finger let go.
fn lift(s: &Step) -> usize {
    ((s.until_ms - s.t_ms) / STEP_MS).max(0) as usize
}

/// The band furthest apart, when one is by more than the tolerance and for long enough.
fn diverges(a: &[Curve], b: &[Curve], height_pt: f64, t: Tolerance, lift: (usize, usize)) -> Option<Divergence> {
    let wide = (t.ms / STEP_MS).max(0) as usize;
    let mut worst: Option<(f64, usize, usize, usize)> = None;
    for (band, (a, b)) in a.iter().zip(b).enumerate() {
        // How far each point of one curve is from the other within the tolerated time, both ways, at the least.
        let gap = |x: &Curve, y: &Curve, i: usize| {
            let near = i.saturating_sub(wide)..(i + wide + 1).min(y.at.len());
            let low = y.low[near.clone()].iter().copied().fold(f64::MAX, f64::min);
            let high = y.high[near].iter().copied().fold(f64::MIN, f64::max);
            (low - x.high[i]).max(x.low[i] - high).max(0.0)
        };
        let coasted = |c: &Curve, lift: usize, i: usize| if i > lift { (c.at[i] - c.at[lift.min(c.at.len() - 1)]).abs() } else { 0.0 };
        let gaps: Vec<f64> = (0..a.at.len().min(b.at.len()))
            .map(|i| gap(a, b, i).max(gap(b, a, i)) - COAST * coasted(a, lift.0, i).max(coasted(b, lift.1, i)))
            .collect();
        let mut from = None;
        let mut most = (0.0, 0);
        for i in 0..=gaps.len() {
            match gaps.get(i).filter(|g| **g > t.points) {
                Some(g) => {
                    from.get_or_insert(i);
                    most = if *g > most.0 { (*g, i) } else { most };
                }
                None => {
                    if let Some(f) = from.take()
                        && ((i - f) as i64 * STEP_MS >= LASTS_MS || i == gaps.len())
                        && worst.is_none_or(|w| most.0 > w.0)
                    {
                        worst = Some((most.0, band, f, most.1));
                    }
                    most = (0.0, 0);
                }
            }
        }
    }
    let (_, band, from, at) = worst?;
    let tall = height_pt / BANDS as f64;
    let points = |c: &Curve| {
        let end = c.at.iter().rposition(|v| Some(v) != c.at.last()).map_or(0, |i| i + 1).max(at);
        c.at.iter().enumerate().take(end + 1).step_by(2).map(|(i, v)| (i as i64 * STEP_MS, tenth(*v))).collect()
    };
    Some(Divergence {
        top_pt: tenth(band as f64 * tall),
        bottom_pt: tenth((band + 1) as f64 * tall),
        from_ms: from as i64 * STEP_MS,
        worst_ms: at as i64 * STEP_MS,
        before_pt: tenth(a[band].at[at]),
        after_pt: tenth(b[band].at[at]),
        before: points(&a[band]),
        after: points(&b[band]),
    })
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;
