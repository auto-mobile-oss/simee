//! The sensors of a device in a container (#210): the guest's sensors HAL is a program of simee's
//! (`crates/emu-container/native/SimeeSensors.java`), started by the guest's init, that talks over a Unix socket to the
//! service a virtual machine's HAL has (`emu_vmm::pipe::sensors`). Values cross when they change, never on a timer.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use emu_container::launch::{Hal, SENSORS_PROGRAM};
use emu_vmm::pipe::sensors::{Feed, SensorService, Sensors};
use sim_core::form_factor::FormFactor;

use crate::container_hal;

/// The sensors the guest's program doesn't have: a gesture, a color and a pulse, which a phone lacks too.
const ABSENT: [&str; 3] = ["wrist-tilt", "rgbc-light", "heart-rate"];

/// The AVD's sensors, as a virtual machine has them.
pub fn of(avd: &emu_avd::Avd) -> Arc<Sensors> {
    let mask = sim_core::goldfish::sensor_mask(|key| avd.get(key).map(str::to_owned), FormFactor::Phone, avd.api_level());
    let absent = ABSENT.iter().filter_map(|name| sim_core::goldfish::sensor_handle(name)).fold(0, |bits, handle| bits | 1 << handle);
    Arc::new(Sensors::new(mask & !absent).with_feed(Feed::OnChange))
}

/// Serves `sensors` to the guest: its socket and its program, both in the AVD's state directory.
pub fn serve(state: &Path, sensors: Arc<Sensors>) -> Result<Hal> {
    container_hal::serve(state, "sensors", SENSORS_PROGRAM, "qemud:sensors", SensorService { sensors, clock: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    fn message(from: &mut UnixStream) -> String {
        let mut head = [0; 4];
        from.read_exact(&mut head).expect("a length");
        let mut body = vec![0; usize::from_str_radix(std::str::from_utf8(&head).expect("hex"), 16).expect("hex")];
        from.read_exact(&mut body).expect("a message");
        String::from_utf8(body).expect("text")
    }

    #[test]
    fn a_guest_gets_a_value_when_it_asks_and_when_it_changes() {
        // A short path: a socket's holds about a hundred bytes.
        let path = std::env::temp_dir().join(format!("emu-sensors-{}", std::process::id()));
        let sensors = Arc::new(Sensors::phone().with_feed(Feed::OnChange));
        let path =
            container_hal::listen(&path, "qemud:sensors", SensorService { sensors: sensors.clone(), clock: None }).expect("listening");
        for _ in 0..2 {
            // The guest's program, and the next one after it ended.
            assert!(sensors.set("light", vec![400.0]));
            let mut guest = UnixStream::connect(&path).expect("connects");
            guest.set_read_timeout(Some(Duration::from_secs(20))).expect("a timeout");
            guest.write_all(b"000clist-sensors000cset-delay:10000bset:light:1").expect("asks");
            assert_eq!(message(&mut guest), sensors.mask.to_string());
            assert_eq!(message(&mut guest), "light:400");
            assert!(message(&mut guest).starts_with("sync:"));
            assert!(sensors.set("light", vec![12.5]));
            assert_eq!(message(&mut guest), "light:12.5");
        }
        let _ = std::fs::remove_file(path);
    }
}
