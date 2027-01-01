//! What `tasks` and `window_mode` run over adb (#2483): `dumpsys activity activities`, and one
//! shell command at a time whose own refusal (`am` often exits 0 on failure) counts as failure.
//! The parsing and the commands are `sim_guest::tasks`'s and `sim_guest::window_mode`'s.

use crate::apps::Adb;

impl Adb {
    /// `dumpsys activity activities`: every task, its activities and windowing state.
    pub fn activities_dump(&self) -> Result<String, String> {
        self.shell("dumpsys activity activities", self.deadlines.query)
    }

    /// Runs one `window_mode` command on the device: what it printed, or why it failed (a non-zero
    /// exit, or `Error:` output on a zero exit).
    pub fn window_command(&self, command: &str) -> Result<String, String> {
        let out = self.shell(command, self.deadlines.start)?;
        match sim_guest::window_mode::refusal(&out) {
            Some(why) => Err(format!("`{command}` failed: {why}")),
            None => Ok(out),
        }
    }
}
