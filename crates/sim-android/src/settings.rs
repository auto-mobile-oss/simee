//! Android's settings provider over adb (#2444): `settings [--user <id>] get|put|delete|list`,
//! the stock path of `sim-api`'s `settings` method. The arguments and the reading of the output
//! are `sim_guest::settings_provider`'s.

use sim_guest::settings_provider as provider;

use crate::apps::Adb;

impl Adb {
    /// `adb shell settings <args>`: what it printed, or why it failed (a non-zero exit, or the
    /// command's own refusal: a bad namespace or user).
    pub fn settings(&self, args: &[String]) -> Result<String, String> {
        let line = provider::command_line(args);
        let out = self.shell(&line, self.deadlines.query)?;
        match provider::refusal(&out) {
            Some(why) => Err(format!("`{line}` failed: {why}")),
            None => Ok(out),
        }
    }
}

// The fake adb is a `/bin/sh` script: unix only.
#[cfg(all(test, unix))]
mod tests {
    use crate::testing::AdbRig;

    #[test]
    fn settings_runs_the_command_on_the_device_and_says_why_it_failed() {
        let rig = AdbRig::new("settings");
        let adb = rig.adb("emulator-5554");
        let args = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(adb.settings(&args("list system")).expect("list"), "accelerometer_rotation=1\nfont_scale=1.0\n");
        assert_eq!(adb.settings(&args("--user 0 list secure")).expect("as a user"), "accelerometer_rotation=1\nfont_scale=1.0\n");
        let e = adb.settings(&args("list bogus")).expect_err("refused");
        assert!(e.contains("settings list bogus") && e.contains("Invalid namespace 'bogus'"), "{e}");
        let log = std::fs::read_to_string(rig.root.join("sdk/platform-tools/adb.log")).expect("log");
        assert!(log.contains("-s emulator-5554 shell settings --user 0 list secure"), "{log}");
    }
}
