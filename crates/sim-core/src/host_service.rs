//! The unit files that run `simee serve` or `simee mcp` as a host service (#4280): a macOS
//! LaunchDaemon plist and a Linux systemd system unit, each restarting the process when it fails
//! and stopping it with SIGTERM, which simee drains on (`sim_api_core::shutdown`: calls in flight
//! stop at a safe point, leases and sessions stay on disk). Only the server is stopped
//! (`KillMode=process`, `AbandonProcessGroup`): the emulators it started run on and the next one
//! finds them. A server killed by hand, with SIGTERM too, comes back. Pure text: nothing here writes a file
//! or talks to launchctl or systemctl.

use std::path::PathBuf;

/// Which command the unit runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Serve,
    Mcp,
}

impl Command {
    fn word(self) -> &'static str {
        match self {
            Command::Serve => "serve",
            Command::Mcp => "mcp",
        }
    }
}

/// The service manager to write for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Launchd,
    Systemd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub command: Command,
    pub manager: Manager,
    /// The `simee` binary, absolute.
    pub exe: PathBuf,
    /// The host config, absolute.
    pub config: PathBuf,
    /// The account the service runs as; required, so a system unit never runs as root by default.
    pub user: String,
    /// The account's home directory, which launchd doesn't give a daemon (systemd sets `HOME`).
    pub home: Option<PathBuf>,
    /// Extra arguments after the subcommand and `--config` (`--http 127.0.0.1:8931` for `mcp`).
    pub args: Vec<String>,
}

/// The unit's label (launchd) or name (systemd without the suffix): `simee-serve`, `simee-mcp`.
pub fn name(command: Command) -> String {
    format!("simee-{}", command.word())
}

/// Where the unit belongs: the LaunchDaemons directory, or systemd's system unit directory.
pub fn path(manager: Manager, command: Command) -> PathBuf {
    match manager {
        Manager::Launchd => PathBuf::from(format!("/Library/LaunchDaemons/dev.simee.{}.plist", command.word())),
        Manager::Systemd => PathBuf::from(format!("/etc/systemd/system/{}.service", name(command))),
    }
}

/// Where a LaunchDaemon's output goes. launchd opens it as the unit's user, who can't create a file in
/// `/var/log`: without the file it never starts the process (exit code 78, `EX_CONFIG`), so installing makes it.
pub fn launchd_log(command: Command) -> PathBuf {
    PathBuf::from(format!("/var/log/{}.log", name(command)))
}

impl Unit {
    /// Checks the fields a unit file can't carry safely: absolute paths, a user name, no newline anywhere.
    pub fn check(&self) -> Result<(), String> {
        // A unit is Unix text whichever host renders it, so "absolute" is the Unix rule. `Path::is_absolute` is
        // the host's: on Windows it refuses `/usr/local/bin/simee`, which has no drive.
        for (what, p) in [("the simee binary", &self.exe), ("the config", &self.config)] {
            if !p.to_string_lossy().starts_with('/') {
                return Err(format!("{what} {} must be an absolute path", p.display()));
            }
        }
        let user_ok = !self.user.is_empty()
            && self.user.len() <= 32
            && !self.user.starts_with('-')
            && self.user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !user_ok {
            return Err(format!("user {:?}: use letters, digits, `_`, `-` and `.`", self.user));
        }
        let home = self.home.as_deref().map(|h| h.to_string_lossy()).unwrap_or_default();
        let lines = [self.exe.to_string_lossy(), self.config.to_string_lossy(), home];
        if lines.iter().any(|s| s.contains(['\n', '\r'])) || self.args.iter().any(|a| a.contains(['\n', '\r'])) {
            return Err("a path or argument holds a line break".into());
        }
        Ok(())
    }

    fn argv(&self) -> Vec<String> {
        let mut v = vec![
            self.exe.to_string_lossy().into_owned(),
            self.command.word().into(),
            "--config".into(),
            self.config.to_string_lossy().into_owned(),
        ];
        v.extend(self.args.iter().cloned());
        v
    }

    /// The unit file's text.
    pub fn render(&self) -> Result<String, String> {
        self.check()?;
        Ok(match self.manager {
            Manager::Launchd => self.plist(),
            Manager::Systemd => self.systemd(),
        })
    }

    fn plist(&self) -> String {
        let args: String = self.argv().iter().map(|a| format!("    <string>{}</string>\n", xml(a))).collect();
        let log = launchd_log(self.command);
        let log = log.display();
        let home = self.home.as_deref().map_or_else(String::new, |h| {
            let h = xml(&h.to_string_lossy());
            format!("  <key>EnvironmentVariables</key>\n  <dict>\n    <key>HOME</key>\n    <string>{h}</string>\n  </dict>\n")
        });
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \x20 <key>Label</key>\n  <string>dev.simee.{cmd}</string>\n\
             \x20 <key>UserName</key>\n  <string>{user}</string>\n\
             {home}\
             \x20 <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n\
             \x20 <key>RunAtLoad</key>\n  <true/>\n\
             \x20 <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n\
             \x20 <key>AbandonProcessGroup</key>\n  <true/>\n\
             \x20 <key>ThrottleInterval</key>\n  <integer>5</integer>\n\
             \x20 <key>ExitTimeOut</key>\n  <integer>{stop}</integer>\n\
             \x20 <key>StandardOutPath</key>\n  <string>{log}</string>\n\
             \x20 <key>StandardErrorPath</key>\n  <string>{log}</string>\n\
             </dict>\n</plist>\n",
            cmd = self.command.word(),
            user = xml(&self.user),
            stop = STOP_TIMEOUT_S,
        )
    }

    fn systemd(&self) -> String {
        let exec: Vec<String> = self.argv().iter().map(|a| systemd_quote(a)).collect();
        format!(
            "[Unit]\nDescription=simee {cmd} (host service)\nAfter=network-online.target\nWants=network-online.target\n\n\
             [Service]\nType=simple\nUser={user}\nExecStart={exec}\nExecReload=/bin/kill -HUP $MAINPID\n\
             KillSignal=SIGTERM\nKillMode=process\nTimeoutStopSec={stop}\n\
             Restart=on-failure\nRestartSec=5\nSuccessExitStatus=143\nRestartForceExitStatus=143\nStateDirectory=simee\nRuntimeDirectory=simee\n\n\
             [Install]\nWantedBy=multi-user.target\n",
            cmd = self.command.word(),
            user = self.user,
            exec = exec.join(" "),
            stop = STOP_TIMEOUT_S,
        )
    }
}

/// How long the service manager waits for the server to exit after its stop signal (launchd's
/// `ExitTimeOut`, systemd's `TimeoutStopSec`) before it kills it. The server's own shutdown is the
/// calls' drain (10 s) and then the wait for stops that are running (600 s, `SHUTDOWN_WAIT` in
/// `sim-api`'s `record::stock`): this stays above their sum, which a test in `sim-api` checks.
/// launchd keeps to 60 s for a system daemon all the same (`launchctl print`, macOS 26).
pub const STOP_TIMEOUT_S: u64 = 660;

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One `ExecStart` word: bare when plain, else double-quoted with `\`, `"` and `%` (a specifier) escaped.
fn systemd_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-:=,@+".contains(&b)) {
        return s.to_owned();
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
#[path = "host_service_tests.rs"]
mod tests;
