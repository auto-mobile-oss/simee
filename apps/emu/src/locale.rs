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
const LIMIT: Duration = Duration::from_secs(30);
/// adbd may still be coming up when the guest reports its boot: tries, this far apart.
const TRIES: u32 = 5;
const BETWEEN: Duration = Duration::from_secs(2);

/// A locale to give the guest when it has booted.
#[derive(Clone)]
pub struct AtBoot {
    adb: PathBuf,
    serial: String,
    command: String,
    /// Set by the first boot that gets it: the framework's restart reports another boot, and the
    /// properties persist over a guest reboot.
    done: Arc<AtomicBool>,
}

impl AtBoot {
    /// None without one of the three flags.
    pub fn new(avd: &emu_avd::Avd, change: &LocaleChange, console_port: u16) -> Option<AtBoot> {
        (!change.is_empty()).then(|| AtBoot {
            adb: emu_avd::Env { sdk_root: avd.sdk_root.clone(), avd_home: PathBuf::new() }.sdk_adb().unwrap_or_else(|| "adb".into()),
            serial: format!("emulator-{console_port}"),
            command: guest_command(change),
            done: Arc::default(),
        })
    }

    /// Starts the change, the first time only.
    pub fn change(&self) {
        if self.done.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        let spawned = std::thread::Builder::new().name("guest-locale".into()).spawn(move || {
            if let Err(e) = this.run() {
                eprintln!("emu: warning: the guest's locale wasn't changed: {e}");
            }
        });
        if let Err(e) = spawned {
            eprintln!("emu: warning: the guest's locale wasn't changed: {e}");
        }
    }

    fn run(&self) -> Result<(), String> {
        let mut last = String::new();
        for i in 0..TRIES {
            if i > 0 {
                std::thread::sleep(BETWEEN);
            }
            match crate::authorize::run(&self.adb, &["-s", &self.serial, "shell", &self.command], LIMIT) {
                Ok(_) => return Ok(()),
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
