//! Drives an Apple Vision Pro's head, gaze and hands the way Simulator.app's visionOS plugin does
//! (#1134): `Hid::vision_camera` and `Hid::vision_manipulator`.
//!
//! `cargo run -p simee-coresim --example vision_input -- <udid> camera <x> <y> <z> <yaw°> <pitch°>`
//! moves the head; `... <udid> pinch <x> <y> [<cx> <cy> <cz> <yaw°> <pitch°>]` looks at the
//! normalized screen point (x, y) from that head pose (default: the origin, level) and pinches
//! the right hand; `... <udid> home` presses the Digital Crown (the home view).

#[cfg(target_os = "macos")]
fn main() {
    use std::time::Duration;

    use sim_core::geometry::Point;
    use sim_core::vision::{self, Hand, LEFT_HAND_OFFSET, Pose, RIGHT_HAND_OFFSET};
    use simee_coresim::Context;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, default: f32| args.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(default);
    let (Some(udid), Some(cmd)) = (args.first(), args.get(1)) else {
        return eprintln!("usage: vision_input <udid> camera x y z yaw pitch | pinch x y [cx cy cz yaw pitch]");
    };
    let pose_at =
        |i: usize| Pose::look([num(i, 0.0), num(i + 1, 0.0), num(i + 2, 0.0)], num(i + 3, 0.0).to_radians(), num(i + 4, 0.0).to_radians());
    let run = || -> simee_coresim::Result<()> {
        simee_coresim::track_sends();
        let set = std::env::var("SIMEE_IOS_DEVICE_SET").ok().filter(|s| !s.is_empty());
        let hid = Context::open(set.as_deref())?.device(udid)?.hid()?;
        match cmd.as_str() {
            "camera" => hid.vision_camera(pose_at(2))?,
            "pinch" => {
                let camera = pose_at(4);
                let at = Point { x: f64::from(num(2, 0.5)), y: f64::from(num(3, 0.5)) };
                let gaze = vision::gaze(camera, at);
                println!("gaze {gaze:?}");
                let left = Hand::at_rest(camera, LEFT_HAND_OFFSET, false);
                for pinching in [false, true, true, false] {
                    hid.vision_manipulator(gaze, left, Hand::at_rest(camera, RIGHT_HAND_OFFSET, pinching))?;
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
            "home" => {
                use simee_coresim::Direction;
                hid.button(sim_core::hid::Button::Home, Direction::Down)?;
                std::thread::sleep(Duration::from_millis(100));
                hid.button(sim_core::hid::Button::Home, Direction::Up)?;
            }
            other => eprintln!("unknown command {other}"),
        }
        simee_coresim::wait_sent(Duration::from_secs(2));
        Ok(())
    };
    if let Err(e) = run() {
        eprintln!("vision_input: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}
