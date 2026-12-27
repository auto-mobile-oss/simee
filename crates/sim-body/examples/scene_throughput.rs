//! How fast the software scene renderer draws a take: a fixed take of a phone turning through
//! `--seconds` of output at `--fps`, at each `--size`, drawn on all cores as `scene_record` draws
//! it, and one JSON line per size on stdout: seconds of render per second of output, frames per
//! second and the process's peak memory. No device and no encoder: the take is the renderer's alone.
//!
//! ```text
//! cargo run --release -p simee-body --example scene_throughput -- \
//!   [--size 1920x1080] [--seconds 10] [--fps 24] [--supersample 2] [--threads N] [--depth 8|16]
//! ```
//! scripts/bench/scene-throughput.sh runs it at 1080p and 4K under the quiet-host protocol.

use std::time::Instant;

use simee_body::body;
use simee_body::scene::camera::Turn;
use simee_body::scene::describe::{self, Ask};
use simee_body::scene::{CameraPose, View};

fn main() {
    if let Err(e) = run() {
        eprintln!("scene_throughput: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let (mut sizes, mut seconds, mut fps, mut ss, mut depth) = (Vec::new(), 10u32, 24u32, 2u32, 8u32);
    let mut threads = std::thread::available_parallelism().map_or(2, usize::from);
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        let number = |v: String| v.parse::<u32>().map_err(|_| format!("{flag}: {v} is not a whole number"));
        match flag.as_str() {
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').ok_or_else(|| format!("--size {v}: expected WxH"))?;
                sizes.push((number(w.to_owned())?, number(h.to_owned())?));
            }
            "--seconds" => seconds = number(value()?)?,
            "--fps" => fps = number(value()?)?,
            "--supersample" => ss = number(value()?)?,
            "--threads" => threads = number(value()?)?.max(1) as usize,
            "--depth" => depth = number(value()?)?,
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if sizes.is_empty() {
        sizes = vec![(1920, 1080), (3840, 2160)];
    }
    if !(1..=120).contains(&fps) || seconds == 0 || !matches!(depth, 8 | 16) {
        return Err("--fps is 1 to 120, --seconds at least 1 and --depth 8 or 16".into());
    }
    let b = body::get("pixel_9").ok_or("no pixel_9 body")?;
    let frames = seconds * fps;
    for size in sizes {
        let ask = Ask {
            finish: b.finish,
            body: b.clone(),
            pose: CameraPose::preset(View::ThreeQuarter),
            turn: Default::default(),
            size,
            shown: None,
            hinge: None,
            angles: None,
        };
        let started = Instant::now();
        let mut done = 0u32;
        while done < frames {
            let batch = (frames - done).min(threads as u32);
            let results: Vec<Result<u64, String>> = std::thread::scope(|scope| {
                (done..done + batch)
                    .map(|i| {
                        let ask = &ask;
                        scope.spawn(move || {
                            // One full turn over the take.
                            let mut a = ask.clone();
                            a.pose.yaw = 360.0 * i as f32 / frames as f32;
                            let solved = describe::solve_with(&a, describe::camera_of(a.pose), Turn::default())?;
                            // The sum of the picture's bytes, so the draw can't be optimized away.
                            Ok(if depth == 16 {
                                describe::render_deep(&a, &solved, None, false, Some(ss)).rgba.iter().map(|&v| u64::from(v)).sum()
                            } else {
                                describe::render_with(&a, &solved, None, false, Some(ss)).rgba.iter().map(|&v| u64::from(v)).sum()
                            })
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|j| j.join().unwrap_or_else(|_| Err("a frame's drawing panicked".into())))
                    .collect()
            });
            for r in results {
                r?;
            }
            done += batch;
        }
        let render = started.elapsed().as_secs_f64();
        println!(
            "{{\"width\":{},\"height\":{},\"fps\":{fps},\"seconds\":{seconds},\"frames\":{frames},\"supersample\":{ss},\"depth\":{depth},\
             \"threads\":{threads},\"render_seconds\":{render:.3},\"render_s_per_output_s\":{:.3},\"frames_per_s\":{:.3},\"peak_rss_mb\":{}}}",
            size.0,
            size.1,
            render / f64::from(seconds),
            f64::from(frames) / render,
            peak_rss_mb().map_or_else(|| "null".to_owned(), |mb| format!("{mb:.1}"))
        );
    }
    Ok(())
}

/// The process's peak resident memory, MB: `getrusage`'s `ru_maxrss` is kilobytes on Linux and
/// bytes on macOS, which std can't read without `unsafe`, so Linux reads `VmHWM` and elsewhere
/// there is none (`null`, not 0).
fn peak_rss_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    Some(line.split_whitespace().next()?.parse::<f64>().ok()? / 1024.0)
}
