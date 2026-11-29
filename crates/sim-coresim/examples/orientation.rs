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
