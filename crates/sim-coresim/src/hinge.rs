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

use std::path::Path;

use sim_core::hinge_relay;

use crate::line_program::LineProgram;
use crate::{Device, Error, Result};

/// The in-device program's source and the entitlements it is linked with.
pub const RELAY_SOURCE: &str = include_str!("../native/hingerelay.m");
pub const RELAY_ENTITLEMENTS: &str = include_str!("../native/hingerelay.entitlements");

/// A running hinge relay program on one iPhone Duo; dropping it ends the program.
pub struct HingeRelay(LineProgram);

impl HingeRelay {
    /// Starts `program` (the built [`RELAY_SOURCE`]) on `device`, an iPhone Duo of a verified
    /// runtime, and waits until its HID service exists. A runtime the relay wasn't verified on is
    /// [`Error::Unsupported`].
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        let info = device.info();
        if !sim_core::duo::folds(&info.device_type_id) {
            return Err(Error::Invalid(format!("{} is not an iPhone Duo: only a Duo has a hinge", info.name)));
        }
        if let Some(why) = hinge_relay::refusal(&info.runtime_id) {
            return Err(Error::Unsupported(why));
        }
        LineProgram::start("hinge relay", device, program).map(Self)
    }

    /// Moves the hinge to `angle` degrees (rounded, and clamped to closed..flat); returns the
    /// whole degrees sent, once their event is dispatched.
    pub fn set(&self, angle: f64) -> Result<u32> {
        let degrees = hinge_relay::degrees(angle).map_err(Error::Invalid)?;
        let line = hinge_relay::line(f64::from(degrees)).map_err(Error::Invalid)?;
        self.0.send(line).map(|()| degrees)
    }

    /// Sets the device's orientation through the relay's orientation picker
    /// ([`hinge_relay::orientation_line`], #3055), once it is written and dispatched. One the relay
    /// has no name for (upside-down) is [`Error::Invalid`].
    pub fn orient(&self, orientation: sim_core::hid::Orientation) -> Result<()> {
        let line = hinge_relay::orientation_line(orientation).map_err(Error::Invalid)?;
        self.0.send(line)
    }

    /// The relay program's pid inside the device.
    pub fn pid(&self) -> i32 {
        self.0.pid()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_program_checks_every_symbol_and_reads_the_payload_format() {
        let symbols = [
            "IOHIDEventSystemClientCreateWithType",
            "IOHIDEventSystemClientSetDispatchQueue",
            "IOHIDEventSystemClientActivate",
            "IOHIDVirtualServiceClientCreateWithCallbacks",
            "IOHIDVirtualServiceClientDispatchEvent",
            "IOHIDEventCreateVendorDefinedEvent",
        ];
        for symbol in symbols {
            assert!(RELAY_SOURCE.contains(&format!(", \"{symbol}\");")), "{symbol} is looked up by name");
        }
        // Every symbol the program looks up is one of these: none goes unchecked.
        assert_eq!(RELAY_SOURCE.matches("        LOOKUP(").count(), symbols.len(), "one LOOKUP per symbol");
        assert!(RELAY_SOURCE.contains(&format!(
            "USAGE_PAGE = {:#x}, USAGE = {:#x}, MAX_PAYLOAD = {}",
            hinge_relay::USAGE_PAGE,
            hinge_relay::USAGE,
            hinge_relay::MAX_PAYLOAD
        )));
        assert!(RELAY_SOURCE.contains("printf(\"ok\\n\")"), "the program answers ok");
        assert!(RELAY_ENTITLEMENTS.contains("com.apple.private.hid.client.admin"));
        for unneeded in ["com.apple.private.hid.client.event-dispatch", "com.apple.private.hid.client.service-protected"] {
            assert!(!RELAY_ENTITLEMENTS.contains(unneeded), "{unneeded}: a virtual service needs only the admin client");
        }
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
        let relay = HingeRelay::start(&device, Path::new(&program)).expect("relay ready");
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
