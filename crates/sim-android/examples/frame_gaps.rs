//! Times the frames a running AVD sends on its display socket, as the desktop reads them
//! (`desktop/src/android.rs`): the gaps between frames and how many the emulator dropped.
//!
//! ```text
//! cargo run --release -p simee-android --example frame_gaps -- <avd> [seconds] [max_width]
//! ```
//!
//! One `key=value` line, like `scripts/android-jank.sh`: `frames`, `fps`, the gap percentiles
//! `p50`, `p90`, `p99` and `max` in ms, and `skipped`, frame numbers the emulator counted that
//! never arrived (docs/research/frame-path-qos.md "Measurement plan"). Frames come only while the
//! guest draws, so run it over a video or a scroll, not an idle home screen.

use std::time::{Duration, Instant};

use sim_core::stream::Input;
use simee_android::display::{Display, Frames};

/// The `q`th percentile (0..=100) of `sorted`, nearest rank; 0 for none.
fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((q / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The report line for frame arrival times (ms since the first) and the frame numbers they carry.
fn report(arrivals_ms: &[f64], numbers: &[u64]) -> String {
    let mut gaps: Vec<f64> = arrivals_ms.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_by(f64::total_cmp);
    let span = arrivals_ms.last().zip(arrivals_ms.first()).map_or(0.0, |(l, f)| l - f);
    let fps = if span > 0.0 { (arrivals_ms.len() - 1) as f64 * 1000.0 / span } else { 0.0 };
    let skipped = numbers.windows(2).map(|w| w[1].saturating_sub(w[0]).saturating_sub(1)).sum::<u64>();
    format!(
        "frames={} fps={fps:.1} p50={:.1} p90={:.1} p99={:.1} max={:.1} skipped={skipped}",
        arrivals_ms.len(),
        percentile(&gaps, 50.0),
        percentile(&gaps, 90.0),
        percentile(&gaps, 99.0),
        gaps.last().copied().unwrap_or(0.0),
    )
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [avd, rest @ ..] = args.as_slice() else {
        return Err("usage: frame_gaps <avd> [seconds] [max_width]".into());
    };
    let seconds: f64 = rest.first().map_or(Ok(20.0), |s| s.parse().map_err(|_| format!("{s} isn't a number of seconds")))?;
    let max_width: u32 = rest.get(1).map_or(Ok(1080), |s| s.parse().map_err(|_| format!("{s} isn't a width")))?;
    let avd_dir = emu_avd::Env::from_env().content_dir(avd).map_err(|e| format!("no AVD named {avd}: {e}"))?;
    let mut display = Display::connect(&avd_dir)?;
    display.request_shared()?;
    display.send(&Input::Hello { max_width })?;
    let mut frames = Frames::new(display.try_clone()?).with_fallback(display.try_clone()?);
    let (mut spare, mut arrivals, mut numbers) = (Vec::new(), Vec::new(), Vec::new());
    let start = Instant::now();
    let end = start + Duration::from_secs_f64(seconds);
    // The first frame is the screen as it is, read at connect, not one the guest just drew.
    let mut first = true;
    while Instant::now() < end {
        let header = frames.newest_frame_into(&mut spare, || true).map_err(|e| e.to_string())?;
        if std::mem::take(&mut first) {
            continue;
        }
        arrivals.push(start.elapsed().as_secs_f64() * 1000.0);
        numbers.push(header.frame);
    }
    println!("avd={avd} seconds={seconds} {}", report(&arrivals, &numbers));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_nearest_rank() {
        let v: Vec<f64> = (1..=10).map(f64::from).collect();
        assert_eq!((percentile(&v, 50.0), percentile(&v, 90.0), percentile(&v, 100.0)), (5.0, 9.0, 10.0));
        assert_eq!(percentile(&[], 50.0), 0.0);
    }

    /// A 60 fps stream with one late frame: the gap shows in p99 and max, the missing frame
    /// number in skipped.
    #[test]
    fn report_counts_gaps_and_skipped_frames() {
        let mut t = vec![0.0];
        for i in 1..100 {
            t.push(t[i - 1] + if i == 50 { 50.0 } else { 16.0 });
        }
        let numbers: Vec<u64> = (0..100).map(|i| if i < 50 { i } else { i + 1 }).collect();
        let line = report(&t, &numbers);
        assert!(
            line.contains("frames=100 fps=") && line.contains("p50=16.0") && line.contains("max=50.0") && line.ends_with("skipped=1"),
            "{line}"
        );
        assert!(report(&[], &[]).starts_with("frames=0 fps=0.0"));
    }
}
