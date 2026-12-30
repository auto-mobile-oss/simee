//! simee's `.xip` reader alone, timed: the archive's checksums, then the expansion, as `tooling_xcode install`
//! runs them, with no signature check, no check of the app and nothing moved. `scripts/bench/xcode-xip.sh` runs it.
//!
//!     cargo run --release -p simee-apple-tooling --example xip_expand -- <file.xip> <new folder>
use std::error::Error;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::time::Instant;

use simee_apple_tooling::xip::{ExpandOptions, Watch, check, expand};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [xip, into] = &args[..] else { return Err("usage: xip_expand <file.xip> <new folder>".into()) };
    let mut file = BufReader::new(File::open(xip)?);
    // Fails on a folder that exists: nothing there is written over.
    fs::create_dir(Path::new(into))?;
    let start = Instant::now();
    check(&mut file, &Watch::NONE)?;
    let checked = start.elapsed();
    let stats = expand(&mut file, Path::new(into), &ExpandOptions::default(), &Watch::NONE)?;
    let expanded = start.elapsed() - checked;
    println!("checked_s={:.2} expanded_s={:.2} files={} bytes={}", checked.as_secs_f64(), expanded.as_secs_f64(), stats.files, stats.bytes);
    Ok(())
}
