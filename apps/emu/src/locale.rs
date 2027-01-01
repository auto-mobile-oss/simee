//! `-change-locale`, `-change-language` and `-change-country` (#3595). As stock, emu sets the
//! guest's properties once it has booted and restarts the framework, which is what reads them. The
//! commands are `sim_core::guest_flags::LocaleChange`'s; here is the adb that runs them, off the
//! device thread that reports the boot.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sim_core::guest_flags::LocaleChange;

/// How long the guest's shell has for the change.
const LIMIT: Duration = Duration::from_secs(120);
/// adbd may still be coming up when the guest reports its boot: tries, this far apart.
const TRIES: u32 = 5;
const BETWEEN: Duration = Duration::from_secs(2);

/// A shell command for the guest when it has booted: its locale, or its refresh rate (`refresh_rate`).
#[derive(Clone)]
pub struct AtBoot {
    adb: PathBuf,
    serial: String,
    command: String,
    /// What the command changes, for the warning when it fails.
    what: &'static str,
    /// Set by the first boot that gets it: the framework's restart reports another boot, and the
    /// properties persist over a guest reboot.
    done: Arc<AtomicBool>,
}

impl AtBoot {
    /// None without one of the three flags.
    pub fn new(avd: &emu_avd::Avd, change: &LocaleChange, console_port: u16) -> Option<AtBoot> {
        (!change.is_empty()).then(|| AtBoot::running(avd, console_port, guest_command(change), "locale"))
    }

    /// `command`, which changes the guest's `what`.
    pub fn running(avd: &emu_avd::Avd, console_port: u16, command: String, what: &'static str) -> AtBoot {
        AtBoot {
            adb: emu_avd::Env { sdk_root: avd.sdk_root.clone(), avd_home: PathBuf::new() }.sdk_adb().unwrap_or_else(|| "adb".into()),
            serial: format!("emulator-{console_port}"),
            command,
            what,
            done: Arc::default(),
        }
    }

    /// Starts the change, the first time only.
    pub fn change(&self) {
        if self.done.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        let spawned = std::thread::Builder::new().name(format!("guest-{}", self.what.replace(' ', "-"))).spawn(move || {
            match this.run() {
                Ok(said) if !said.trim().is_empty() => eprintln!("emu: the guest's {}: {}", this.what, said.trim()),
                Ok(_) => {}
                Err(e) => eprintln!("emu: warning: the guest's {} wasn't changed: {e}", this.what),
            }
        });
        if let Err(e) = spawned {
            eprintln!("emu: warning: the guest's {} wasn't changed: {e}", self.what);
        }
    }

    fn run(&self) -> Result<String, String> {
        let mut last = String::new();
        for i in 0..TRIES {
            if i > 0 {
                std::thread::sleep(BETWEEN);
            }
            match crate::authorize::run(&self.adb, &["-s", &self.serial, "shell", &self.command], LIMIT) {
                Ok(said) => return Ok(said),
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

/// The change as `adb shell` runs it: as root where the image has `su` (every image but a Play
/// Store one), since SELinux keeps these properties from the shell's own user.
fn guest_command(change: &LocaleChange) -> String {
    let script = change.shell_script();
    format!("if su 0 true 2>/dev/null; then su 0 sh -c '{script}'; else {script}; fi")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_change_runs_as_root_where_it_can() {
        let change = LocaleChange { locale: Some("fr-FR".into()), ..Default::default() };
        let script = change.shell_script();
        assert!(!script.contains('\''), "quoted once more: {script}");
        assert_eq!(guest_command(&change), format!("if su 0 true 2>/dev/null; then su 0 sh -c '{script}'; else {script}; fi"));
    }
}
