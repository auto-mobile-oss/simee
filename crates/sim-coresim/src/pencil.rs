//! The Apple Pencil on an iPad with pressure, tilt and hover (#4124; docs/research/ipad-pencil.md).
//!
//! A small in-device program ([`PENCIL_SOURCE`], built by the caller for the device's simulator SDK
//! with [`PENCIL_ENTITLEMENTS`] linked into `__TEXT,__entitlements`) owns a virtual HID service
//! that backboardd takes for the pencil's digitizer; [`Pencil::send`] writes it one line per event
//! ([`sim_core::pencil`]). A touch still down when the program ends is cancelled.

use std::cell::Cell;
use std::path::Path;

use sim_core::form_factor::FormFactor;
use sim_core::geometry::Point;
use sim_core::pencil::{Hold, Tip};
use sim_core::stylus::PenPhase;

use crate::line_program::LineProgram;
use crate::{Device, Error, Result};

/// The in-device program's source and the entitlements it is linked with.
pub const PENCIL_SOURCE: &str = include_str!("../native/pencil.m");
pub const PENCIL_ENTITLEMENTS: &str = include_str!("../native/pencil.entitlements");

/// A running pencil program on one iPad; dropping it ends the program.
pub struct Pencil {
    program: LineProgram,
    tip: Cell<Tip>,
}

impl Pencil {
    /// Starts `program` (the built [`PENCIL_SOURCE`]) on `device`, an iPad of a verified runtime,
    /// and waits until its HID service exists.
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        let info = device.info();
        if info.form_factor != Some(FormFactor::Tablet) {
            return Err(Error::Invalid(format!("{} is not an iPad: only an iPad takes the Apple Pencil", info.name)));
        }
        if let Some(why) = sim_core::pencil::refusal(&info.runtime_id) {
            return Err(Error::Unsupported(why));
        }
        Ok(Self { program: LineProgram::start("pencil", device, program)?, tip: Cell::default() })
    }

    /// Sends one event: the tip at `at` (0 to 1 across the panel), once it is dispatched.
    pub fn send(&self, at: Point, phase: PenPhase, hold: Hold) -> Result<()> {
        let Some((line, tip)) = self.tip.get().next(at, phase, hold).map_err(Error::Invalid)? else { return Ok(()) };
        self.program.send(line)?;
        self.tip.set(tip);
        Ok(())
    }

    /// Where the tip was left.
    pub fn tip(&self) -> Tip {
        self.tip.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_checks_every_symbol_and_takes_the_usage_and_line_format() {
        assert_eq!(PENCIL_SOURCE.matches("        LOOKUP(").count(), 11, "each symbol the program calls is looked up by name");
        let usage = format!("USAGE_PAGE = {:#04x}, USAGE = {:#x}", sim_core::pencil::USAGE_PAGE, sim_core::pencil::USAGE);
        assert!(PENCIL_SOURCE.contains(&usage), "{usage}");
        let (line, _) = Tip::Away.next(Point::new(0.5, 0.5), PenPhase::Down, Hold::default()).expect("ok").expect("a line");
        assert!(PENCIL_SOURCE.contains(&format!("&azimuth) != {}", line.split_whitespace().count())), "{line}");
        assert!(PENCIL_ENTITLEMENTS.contains("com.apple.private.hid.client.admin"));
    }
}
