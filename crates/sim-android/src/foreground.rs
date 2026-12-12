//! `foreground` over adb (#2447): the stock path of `sim-api`'s `foreground`, one `adb shell`
//! running `sim_core::foreground::ANDROID_COMMAND` (the resumed activity, the keyguard, the
//! wakefulness and the display's rotation) and read by `sim_core::foreground::android`.

use sim_core::foreground::{ANDROID_COMMAND, Foreground, android};

use crate::apps::Adb;

impl Adb {
    /// What is in front of the device, in one shell.
    pub fn foreground(&self) -> Result<Foreground, String> {
        self.shell(ANDROID_COMMAND, self.deadlines.query).map(|out| android(&out))
    }
}
