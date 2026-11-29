//! Checks `Device::orientation` on a booted iPhone or iPad: turns it through all four orientations
//! with `set_orientation`, reads each back, and times the read (the desktop polls it to follow
//! rotations made outside its window). Leaves the device in portrait.
//!
//! `cargo run -p simee-coresim --example orientation -- <udid>` (in `SIMEE_IOS_DEVICE_SET`'s set, if set)

#[cfg(target_os = "macos")]
fn main() {
    use std::time::{Duration, Instant};

    use simee_coresim::{Context, Orientation};

    let Some(udid) = std::env::args().nth(1) else {
        return eprintln!("usage: orientation <udid>");
    };
    let run = || -> simee_coresim::Result<bool> {
        // `SIMEE_IOS_DEVICE_SET` names a device set of its own, as it does for simee.
        let set = std::env::var("SIMEE_IOS_DEVICE_SET").ok().filter(|s| !s.is_empty());
        let device = Context::open(set.as_deref())?.device(&udid)?;
        println!("now {:?}", device.orientation()?);
        let mut all = true;
        for o in Orientation::ALL.into_iter().cycle().skip(1).take(4) {
            device.set_orientation(o)?;
            std::thread::sleep(Duration::from_millis(500));
            let read = device.orientation()?;
            all &= read == Some(o);
            println!("set {} read {:?}", o.as_str(), read);
        }
        // How long the read lags a `set_orientation` (the desktop's window ignores a stale read
        // for this long): poll every 2 ms until the device reports the new orientation.
        let mut lags = Vec::new();
        for o in Orientation::ALL.into_iter().cycle().skip(1).take(12) {
            let set = Instant::now();
            device.set_orientation(o)?;
            while device.orientation()? != Some(o) && set.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(2));
            }
            lags.push(set.elapsed());
            std::thread::sleep(Duration::from_millis(300));
        }
        lags.sort();
        println!("lag to read back: min {:?} median {:?} max {:?}", lags[0], lags[lags.len() / 2], lags[lags.len() - 1]);
        let started = Instant::now();
        for _ in 0..200 {
            device.orientation()?;
        }
        println!("read: {:?} each", started.elapsed() / 200);
        Ok(all)
    };
    match run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(2),
        Err(e) => {
            eprintln!("orientation: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}
