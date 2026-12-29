//! `--log-format`, `--log-sink`, `--log-level` and `--log-dir` of `simee serve` and `simee mcp`
//! (#4242), over `SIMEE_LOG_*`. The settings and the lines are `sim_core::serve_log`'s.

use std::path::{Path, PathBuf};

use anyhow::Result;
use sim_core::serve_log::{self, Flags, Settings};

#[derive(clap::Args, Clone, Debug, Default)]
pub struct LogArgs {
    /// Log line format on stderr and in the log file: `text` (the default) or `json` (one object
    /// per line: time, level, target, message, and device, method, session or lease when known).
    /// `$SIMEE_LOG_FORMAT`.
    #[arg(long, value_name = "FORMAT")]
    log_format: Option<String>,
    /// Where logs go: `stderr` (the default), `file` or `both`. `$SIMEE_LOG_SINK`.
    #[arg(long, value_name = "SINK")]
    log_sink: Option<String>,
    /// Which lines are kept: a level (`error`, `warn`, `info`, `debug`, `trace`, `off`) or
    /// `RUST_LOG`-style directives such as `warn,sim_mcp=debug`. Default `info`. `$SIMEE_LOG_LEVEL`.
    #[arg(long, value_name = "LEVEL")]
    log_level: Option<String>,
    /// The log directory: the log file of `--log-sink file|both`. (`simee --log-dir DIR --autostart
    /// <command>` is where an auto-started server's `serve.log` goes.) Default `serve` in the state directory. `$SIMEE_LOG_DIR`.
    #[arg(long, value_name = "DIR")]
    log_dir: Option<PathBuf>,
}

impl LogArgs {
    fn flags(&self, dir: Option<&Path>) -> Flags {
        let dir = self.log_dir.clone().or_else(|| dir.map(Path::to_owned));
        Flags { format: self.log_format.clone(), sink: self.log_sink.clone(), level: self.log_level.clone(), dir }
    }

    /// Makes these settings the process's logger; `name` (`serve` or `mcp`) names the log file,
    /// `simee-<name>.log`, and `dir` is `simee --log-dir`'s, before the command. `configured` is the
    /// host config's `logging.file`, written beside stderr unless a sink or a directory is given.
    /// Stdout is never a sink. With any of them given, the server's heartbeat line starts too.
    pub fn install(&self, name: &str, dir: Option<&Path>, configured: Option<&Path>) -> Result<()> {
        let mut flags = self.flags(dir);
        if configured.is_some() && flags.sink.is_none() && std::env::var_os(serve_log::SINK_ENV).is_none_or(|v| v.is_empty()) {
            flags.sink = Some("both".into());
        }
        let settings = Settings::resolve(&flags, |k| std::env::var(k).ok()).map_err(anyhow::Error::msg)?;
        let file = if settings.sink == serve_log::Sink::Stderr {
            None
        } else if let Some(file) = configured.filter(|_| settings.dir.is_none()) {
            Some(file.to_owned())
        } else {
            let dir = settings.dir.clone().or_else(|| sim_api::state_dir().map(|d| d.join("serve")));
            Some(serve_log::file_in(
                &dir.ok_or_else(|| anyhow::anyhow!("no log directory: give --log-dir or set SIMEE_LOG_DIR"))?,
                &format!("simee-{name}.log"),
            ))
        };
        serve_log::init(settings, file.as_deref()).map_err(|e| anyhow::anyhow!("cannot start logging: {e}"))?;
        sim_api::log_heartbeat();
        Ok(())
    }
}
