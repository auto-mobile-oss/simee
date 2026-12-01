//! The iPhone Duo's hinge at any angle, continuously (#887; docs/research/duo-continuous-hinge.md).
//!
//! The HID channel can't carry a hinge angle (the guest drops an Indigo message of the hinge-angle
//! event type), so this goes the way Xcode 27.2's hinge slider does: through the Duo runtime's
//! device-state relay in `locationd`, fed by vendor-defined HID events. A small in-device program
//! ([`RELAY_SOURCE`], built by the caller for the device's simulator SDK with
//! [`RELAY_ENTITLEMENTS`] linked into `__TEXT,__entitlements`) owns the virtual HID service those
//! events come from; [`HingeRelay::set`] writes it one payload per angle
//! ([`sim_core::hinge_relay`]). The relay moves its hinge to each value over 0.3 s and SpringBoard's
//! continuous fold follows, so a caller sends values as a slider moves (every
//! [`sim_core::hinge_relay::SEND_EVERY`] or so).

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use sim_core::hinge_relay;

use crate::{Device, Error, Result};

/// The in-device program's source and the entitlements it is linked with.
pub const RELAY_SOURCE: &str = include_str!("../native/hingerelay.m");
pub const RELAY_ENTITLEMENTS: &str = include_str!("../native/hingerelay.entitlements");

/// How long the program may take to make its HID service and say `ready`.
const READY_WITHIN: Duration = Duration::from_secs(10);

/// A running hinge relay program on one iPhone Duo. Dropping it closes the program's stdin, and
/// the program exits.
pub struct HingeRelay {
    pid: i32,
    input: std::io::PipeWriter,
}

impl HingeRelay {
    /// Starts `program` (the built [`RELAY_SOURCE`]) on `device`, an iPhone Duo of a verified
    /// runtime, and waits until its HID service exists.
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        let info = device.info();
        if !sim_core::duo::folds(&info.device_type_id) {
            return Err(Error::Invalid(format!("{} is not an iPhone Duo: only a Duo has a hinge", info.name)));
        }
        if let Some(why) = hinge_relay::refusal(&info.runtime_id) {
            return Err(Error::Service { op: "hinge", message: why });
        }
        let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?;
        let (pid, input, output) = device.exec_piped(path, &[], &[])?;
        let (tx, rx) = mpsc::channel();
        // The first line says whether the program is ready; later lines (errors for lines it
        // couldn't read) are drained so the program never blocks on a full pipe.
        std::thread::Builder::new()
            .name("hinge-relay-out".into())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                let mut first = String::new();
                let read = reader.read_line(&mut first).map(|_| first);
                drop(tx.send(read));
                for _ in reader.lines() {}
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        let unready = |message: String| {
            crate::procs::signal(pid, libc::SIGKILL).ok();
            Err(Error::Service { op: "hinge relay", message })
        };
        match rx.recv_timeout(READY_WITHIN) {
            Ok(Ok(line)) if line.trim() == "ready" => Ok(Self { pid, input }),
            Ok(Ok(line)) if line.is_empty() => unready("the relay program exited before it was ready".into()),
            Ok(Ok(line)) => unready(line.trim().to_string()),
            Ok(Err(e)) => unready(format!("reading the relay program: {e}")),
            Err(_) => unready(format!("the relay program wasn't ready in {}s", READY_WITHIN.as_secs())),
        }
    }

    /// Moves the hinge to `angle` degrees (rounded, and clamped to closed..flat); returns the
    /// whole degrees sent.
    pub fn set(&mut self, angle: f64) -> Result<u32> {
        let degrees = hinge_relay::degrees(angle).map_err(Error::Invalid)?;
        let line = hinge_relay::line(f64::from(degrees)).map_err(Error::Invalid)?;
        self.input
            .write_all(line.as_bytes())
            .map_err(|e| Error::Service { op: "hinge", message: format!("the relay program stopped: {e}") })?;
        Ok(degrees)
    }

    /// The relay program's pid inside the device.
    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_checks_every_symbol_and_reads_the_payload_format() {
        for symbol in [
            "IOHIDEventSystemClientCreateWithType",
            "IOHIDVirtualServiceClientCreateWithCallbacks",
            "IOHIDVirtualServiceClientDispatchEvent",
            "IOHIDEventCreateVendorDefinedEvent",
        ] {
            assert!(RELAY_SOURCE.contains(&format!("\"{symbol}\"")), "{symbol} is looked up by name");
        }
        assert!(RELAY_SOURCE.contains(&format!(
            "USAGE_PAGE = {:#x}, USAGE = {:#x}, MAX_PAYLOAD = {}",
            hinge_relay::USAGE_PAGE,
            hinge_relay::USAGE,
            hinge_relay::MAX_PAYLOAD
        )));
        assert!(RELAY_ENTITLEMENTS.contains("com.apple.private.hid.client.admin"));
    }

    /// Against a booted iPhone Duo: `SIMEE_E2E_UDID=<duo> SIMEE_E2E_HINGE_RELAY=<built program>
    /// cargo test -p simee-coresim hinge -- --ignored`. Sweeps the hinge open and closed again.
    #[test]
    #[ignore = "needs a booted iPhone Duo and the built relay program"]
    fn sweeps_a_live_duo() {
        let (Ok(udid), Ok(program)) = (std::env::var("SIMEE_E2E_UDID"), std::env::var("SIMEE_E2E_HINGE_RELAY")) else {
            panic!("set SIMEE_E2E_UDID and SIMEE_E2E_HINGE_RELAY");
        };
        let context = crate::Context::new().expect("service");
        let device = context.device(&udid).expect("device");
        let mut relay = HingeRelay::start(&device, Path::new(&program)).expect("relay ready");
        let steps = 90;
        for i in 0..=steps {
            relay.set(150.0 * f64::from(i) / f64::from(steps)).expect("open");
            std::thread::sleep(Duration::from_secs_f64(hinge_relay::SEND_EVERY));
        }
        std::thread::sleep(Duration::from_secs(2));
        for i in (0..=steps).rev() {
            relay.set(150.0 * f64::from(i) / f64::from(steps)).expect("close");
            std::thread::sleep(Duration::from_secs_f64(hinge_relay::SEND_EVERY));
        }
        assert_eq!(relay.set(500.0).expect("clamped"), 180);
        assert_eq!(relay.set(-3.0).expect("clamped"), 0);
    }
}
