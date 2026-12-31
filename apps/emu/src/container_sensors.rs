//! The sensors of a device in a container (#210): the guest's sensors HAL is a program of simee's
//! (`crates/emu-container/native/SimeeSensors.java`), started by the guest's init, that talks over a Unix socket to the
//! service a virtual machine's HAL has (`emu_vmm::pipe::sensors`). Values cross when they change, never on a timer.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use anyhow::{Context as _, Result};
use emu_container::launch::{self, SENSORS_PROGRAM};
use emu_vmm::pipe::sensors::{Feed, SensorService, Sensors};
use emu_vmm::pipe::{PipeCtx, PipeService as _, WorkerEvent};
use sim_core::form_factor::FormFactor;

/// The sensors the guest's program doesn't have: a gesture, a color and a pulse, which a phone lacks too.
const ABSENT: [&str; 3] = ["wrist-tilt", "rgbc-light", "heart-rate"];

/// The AVD's sensors, as a virtual machine has them.
pub fn of(avd: &emu_avd::Avd) -> Arc<Sensors> {
    let mask = sim_core::goldfish::sensor_mask(|key| avd.get(key).map(str::to_owned), FormFactor::Phone, avd.api_level());
    let absent = ABSENT.iter().filter_map(|name| sim_core::goldfish::sensor_handle(name)).fold(0, |bits, handle| bits | 1 << handle);
    Arc::new(Sensors::new(mask & !absent).with_feed(Feed::OnChange))
}

/// Serves `sensors` to the guest: its socket and its program, both in the AVD's state directory.
pub fn serve(state: &Path, sensors: Arc<Sensors>) -> Result<launch::Sensors> {
    let program = state.join("sensors.dex");
    std::fs::write(&program, SENSORS_PROGRAM).with_context(|| format!("writing {}", program.display()))?;
    let socket = listen(&state.join("sensors.sock"), sensors)?;
    Ok(launch::Sensors { socket, program })
}

fn listen(path: &Path, sensors: Arc<Sensors>) -> Result<PathBuf> {
    // Stale after a crash.
    let _ = std::fs::remove_file(path);
    let what = || format!("making the sensors' socket {}", path.display());
    let listener = UnixListener::bind(path).with_context(what)?;
    // The guest's users aren't this one, and the directory lets no other user of the host in.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).with_context(what)?;
    let service = SensorService { sensors, clock: None };
    std::thread::Builder::new().name("sensors".into()).spawn(move || {
        for (stream, conn) in listener.incoming().flatten().zip(1..) {
            if let Err(e) = answer(stream, conn, &service) {
                eprintln!("emu: sensors: {e:#}");
            }
        }
    })?;
    Ok(path.to_owned())
}

/// Connects one start of the guest's program to the service, until either end is gone.
fn answer(stream: UnixStream, conn: u64, service: &SensorService) -> Result<()> {
    let (events, sent) = mpsc::channel();
    let handler = service.open("qemud:sensors", PipeCtx { conn, events }).context("no sensor service")?;
    let handler = Arc::new(Mutex::new(handler));
    let (mut from, own) = (stream.try_clone()?, handler.clone());
    // Both threads write, each while it holds the handler, so a message is never split by another.
    std::thread::Builder::new().name("sensors-in".into()).spawn(move || {
        let mut data = [0; 1024];
        while let Ok(n @ 1..) = from.read(&mut data) {
            let mut handler = own.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = Vec::new();
            if !handler.guest_data(&data[..n], &mut out) || from.write_all(&out).is_err() {
                break;
            }
        }
        own.lock().unwrap_or_else(PoisonError::into_inner).closed();
    })?;
    std::thread::Builder::new().name("sensors-out".into()).spawn(move || {
        let mut to = stream;
        while let Ok(WorkerEvent::Host { msg, .. }) = sent.recv() {
            let mut handler = handler.lock().unwrap_or_else(PoisonError::into_inner);
            let mut out = Vec::new();
            if !handler.host_msg(msg, &mut out) || to.write_all(&out).is_err() {
                break;
            }
        }
        let _ = to.shutdown(std::net::Shutdown::Both);
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let path = listen(&path, sensors.clone()).expect("listening");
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

    #[test]
    fn the_program_is_its_source() {
        let native = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/emu-container/native");
        let read = |name: &str| std::fs::read(native.join(name)).expect(name);
        assert_eq!(read("SimeeSensors.dex"), SENSORS_PROGRAM);
        let sum = |name: &str| format!("{}  {name}\n", sim_core::desktop_fetch::sha256_hex(read(name).as_slice()).expect("sum"));
        let now = sum("SimeeSensors.java") + &sum("SimeeSensors.dex");
        assert_eq!(String::from_utf8(read("SimeeSensors.sha256")).expect("text"), now, "run crates/sim-android/native/build.sh");
    }
}
