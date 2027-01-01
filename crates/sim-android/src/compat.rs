//! The app compatibility framework's commands over a chosen adb transport (#2589): `dumpsys
//! platform_compat` and the setters run through simee's own adb client (the native path) or the
//! `adb` binary (the stock path), never one in place of the other, so a call can say which ran.
//! The commands and the reading of their output are `sim_guest::compat`'s.

use std::time::Duration;

use crate::adb::AdbOps;
use crate::apps::{Adb, shell_quote};

/// `word` for the guest's shell, quoted only when it has to be.
fn word(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "_-.:/=,@+".contains(c)) { w.to_owned() } else { shell_quote(w) }
}

/// How long one compat command may take.
const LIMIT: Duration = Duration::from_secs(30);

/// Which adb transport runs a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// simee's own adb client, with no adb binary.
    Native,
    /// The `adb` binary.
    Stock,
}

impl Adb {
    /// Whether `transport` can run a command on this device: the native client needs a device simee
    /// reaches itself (`SIMEE_ADB` not `binary`), the stock one an `adb` binary.
    pub fn can_run_on(&self, transport: Transport) -> Result<(), String> {
        match transport {
            Transport::Native if self.native.is_none() => {
                Err("simee's own adb client isn't in use for this device (SIMEE_ADB=binary, or an emulator it doesn't run)".to_owned())
            }
            Transport::Native => Ok(()),
            Transport::Stock => self.binary().map(|_| ()),
        }
    }

    /// `argv` as one shell command on `transport`: its output (stdout then stderr), and whether it
    /// exited 0.
    pub fn shell_argv(&self, transport: Transport, argv: &[String]) -> Result<(bool, String), String> {
        self.can_run_on(transport)?;
        let command = argv.iter().map(|w| word(w)).collect::<Vec<_>>().join(" ");
        let ran = match (transport, &self.native) {
            (Transport::Native, Some(native)) => native.shell(&command, LIMIT),
            _ => crate::adb::Binary { adb: self.binary()?, serial: &self.serial }.shell(&command, LIMIT),
        };
        ran.map(|r| (r.ok, r.text)).map_err(crate::adb::OpError::message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_quoted_only_when_needed() {
        let line = |w: &[&str]| w.iter().map(|w| word(w)).collect::<Vec<_>>().join(" ");
        assert_eq!(line(&["am", "compat", "enable", "DOWNSCALED", "com.a"]), "am compat enable DOWNSCALED com.a");
        assert_eq!(line(&["x", "a b", "it's", ""]), "x 'a b' 'it'\\''s' ''");
    }
}
