//! The simulated BLE peripheral beside a device's guest (#2524), over emu's console (`ble`).

use std::time::Duration;

use sim_core::ble_console::{Command, Status};

/// emu waits up to 7 s for netsimd and the controller at a start, and answers a call made meanwhile after it.
const ANSWER: Duration = Duration::from_secs(20);

impl crate::Device {
    /// Runs `command` and says how the peripheral is after it. Needs simee's emu.
    pub fn ble(&self, command: &Command) -> Result<Status, String> {
        let port = self.running_simee("a simulated BLE peripheral")?.console_port;
        Status::parse(&crate::console::send_within(port, &[format!("ble {}", command.words()?)], ANSWER)?)
    }
}
