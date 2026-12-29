//! The real [`Host`] for device providers (#4122): runs `adb` and the user's commands as child
//! processes (argv only, no shell), with a deadline, and builds the configured providers.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sim_core::broker::provider::{AdbProvider, CommandProvider, Config, Host, Provider, Providers, Spec};

/// How long one command may run before it is killed and counts as failed.
const DEADLINE: Duration = Duration::from_secs(120);

/// Runs programs; `adb` is the SDK's platform-tools one when there is one, else the PATH's.
pub(super) struct SystemHost {
    adb: std::cell::OnceCell<Option<std::path::PathBuf>>,
}

impl SystemHost {
    /// The SDK's adb, resolved the first time a command needs it.
    fn adb_path(&self) -> Option<&std::path::PathBuf> {
        self.adb.get_or_init(|| crate::host_android().adb()).as_ref()
    }

    pub(super) fn new() -> SystemHost {
        SystemHost { adb: std::cell::OnceCell::new() }
    }
}

impl Host for SystemHost {
    fn run(&mut self, argv: &[String], env: &[(&str, &str)]) -> Result<String, String> {
        let (program, args) = argv.split_first().ok_or("an empty command")?;
        let program = match program.as_str() {
            "adb" => self.adb_path().map_or_else(|| program.clone(), |adb| adb.to_string_lossy().into_owned()),
            _ => program.clone(),
        };
        let program = &program;
        let mut child = Command::new(program)
            .args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("can't run `{program}`: {e}"))?;
        // Read both pipes on threads so a chatty command can't fill one and stall.
        let drain = |mut r: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = r.read_to_string(&mut s);
                s
            })
        };
        let out = drain(Box::new(child.stdout.take().ok_or("no stdout")?));
        let err = drain(Box::new(child.stderr.take().ok_or("no stderr")?));
        let start = Instant::now();
        let pace = sim_core::child_wait::Pace::new(Duration::from_millis(20));
        let status = loop {
            match child.try_wait().map_err(|e| format!("`{program}`: {e}"))? {
                Some(s) => break s,
                None if start.elapsed() >= DEADLINE => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("`{program}` ran past {}s and was stopped", DEADLINE.as_secs()));
                }
                None => pace.rest(),
            }
        };
        let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
        if status.success() { Ok(out) } else { Err(format!("`{program}` exited {status}: {}", err.trim())) }
    }
}

/// The providers `<state dir>/broker/providers.json` names; none when it is absent or unreadable.
pub(super) struct Configured {
    providers: BTreeMap<String, Box<dyn Provider>>,
}

impl Configured {
    pub(super) fn load(state: &Path) -> Configured {
        let text = std::fs::read_to_string(state.join("broker").join("providers.json")).unwrap_or_default();
        let config = serde_json::from_str(&text).ok().and_then(|v| Config::parse(&v).ok()).unwrap_or_default();
        let providers = config
            .providers
            .into_iter()
            .map(|(name, spec)| {
                let p: Box<dyn Provider> = match spec {
                    Spec::Adb { address } => Box::new(AdbProvider { address, host: SystemHost::new() }),
                    Spec::Command { start, stop } => Box::new(CommandProvider { start, stop, host: SystemHost::new() }),
                };
                (name, p)
            })
            .collect();
        Configured { providers }
    }
}

impl Providers for Configured {
    fn get(&mut self, name: &str) -> Option<&mut dyn Provider> {
        Some(self.providers.get_mut(name)?.as_mut())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_configured_without_a_file() {
        let dir = std::env::temp_dir().join(format!("simee-providers-none-{}", std::process::id()));
        assert!(Configured::load(&dir).get("any").is_none());
    }

    #[test]
    fn a_file_names_its_providers() {
        let dir = sim_core::scratch::Scratch::new("simee-providers-file");
        std::fs::create_dir_all(dir.join("broker")).expect("dir");
        std::fs::write(dir.join("broker").join("providers.json"), r#"{"providers":{"lab":{"kind":"adb","address":"h:5555"}}}"#)
            .expect("write");
        let mut c = Configured::load(&dir);
        assert!(c.get("lab").is_some() && c.get("other").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_program_and_reports_failure_with_stderr() {
        let sh = |s: &str| vec!["/bin/sh".to_owned(), "-c".to_owned(), s.to_owned()];
        assert_eq!(SystemHost::new().run(&sh("echo \"$X\""), &[("X", "hi")]).expect("runs"), "hi\n");
        let e = SystemHost::new().run(&sh("echo bad >&2; exit 3"), &[]).expect_err("fails");
        assert!(e.contains("bad") && e.contains('3'), "{e}");
        assert!(SystemHost::new().run(&["/no/such/program".to_owned()], &[]).is_err());
    }
}
