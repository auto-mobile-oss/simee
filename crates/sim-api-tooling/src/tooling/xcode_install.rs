//! `tooling_xcode {action: install}` (#3662): an Xcode from a `.xip` this host can read. The parameters, Apple's
//! tools behind `sim_apple_tooling::xcode_install`, which decides and does the rest, and the answer, which says
//! what of the Xcode's setup is still missing. No license is accepted here and nothing runs as root.

use std::path::PathBuf;

use serde_json::Value;
use sim_apple_tooling::apple_setup;
use sim_apple_tooling::xcode_install::{Request, Source, parse_sha256};
use sim_core::backend::Requested;

use super::xcode_get::{self, Fetch};
use crate::params::{opt_bool, str_param};

/// The parameters no other `tooling_xcode` call takes.
pub(crate) const ONLY: &[&str] = &["xip", "xip_sha256", "dir", "pin", "backend", "timeout_ms"];

/// What an install is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub request: Request,
    /// Save the installed Xcode as simee's own pin.
    pub pin: bool,
    /// No `xip` was named: `xcode_get` gets it first, and `request.source` is only where it looks.
    pub fetch: Option<Fetch>,
}

/// `version`, `xip`, `xip_sha256`, `dir`, `backend`, `pin` and `timeout_ms`.
pub(crate) fn options(p: &Value) -> Result<Install, String> {
    if str_param(p, "developer_dir").is_some() {
        return Err("`action: install` names the release with `version` and its folder with `dir`, not `developer_dir`".into());
    }
    if opt_bool(p, "dry_run")?.unwrap_or(false) {
        return Err("`action: install` has no `dry_run`".into());
    }
    let version = str_param(p, "version").ok_or("`action: install` needs `version`, a final release such as 27.2")?;
    let backend = Requested::parse(str_param(p, "backend"))?;
    let (source, fetch) = match str_param(p, "xip") {
        Some(xip) => (Source::parse(xip)?, None),
        None => {
            let fetch = xcode_get::fetch(p)?;
            (Source::Local(fetch.folder.clone()), Some(fetch))
        }
    };
    if p.get("timeout_ms").is_some_and(|v| !v.is_null()) && (fetch.is_none() || backend == Requested::Stock) {
        return Err("`timeout_ms` is how long to wait for your browser's download: it goes with neither `xip` nor `backend: stock`".into());
    }
    let dir = PathBuf::from(str_param(p, "dir").map_or_else(apple_setup::xcode_dir, str::to_owned));
    if !dir.is_absolute() {
        return Err(format!("`dir` '{}' must be an absolute path", dir.display()));
    }
    Ok(Install {
        request: Request {
            version: apple_setup::parse_xcode(version)?,
            source,
            sha256: str_param(p, "xip_sha256").map(parse_sha256).transpose()?,
            dir,
            backend,
        },
        pin: opt_bool(p, "pin")?.unwrap_or(false),
        fetch,
    })
}

#[cfg(unix)]
pub(crate) use unix::{FirstRun, Tools, ended, here, with};

/// Installs on this host.
#[cfg(not(unix))]
pub(crate) fn here(_: &std::path::Path, _: &[sim_apple_tooling::xcode_remove::Installed], _: &Install) -> Result<Value, String> {
    Err(NOT_HERE.into())
}

pub(crate) const NOT_HERE: &str = "an Xcode is installed on macOS only";

#[cfg(unix)]
mod unix {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use serde_json::{Value, json};
    use sim_apple_tooling::xcode_install::{Fail, Host, Outcome, REQUIREMENT, run};
    use sim_apple_tooling::xcode_remove::Installed;
    use sim_apple_tooling::{xcode_prepare, xcode_releases};

    use super::Install;
    use crate::progress::{call_canceled, call_step};
    use crate::tooling::setup::{Exec, run_command_said};
    use crate::tooling::{apple, change, xcode};

    /// How long a tool gets after each signal once the call is canceled.
    const GRACE: Duration = Duration::from_secs(5);

    /// Apple's tools at their fixed places; a test names fakes.
    pub(crate) struct Tools {
        pub pkgutil: PathBuf,
        pub codesign: PathBuf,
        pub xip: PathBuf,
        /// Bytes free on a folder's volume.
        pub free: fn(&Path) -> Option<u64>,
    }

    impl Default for Tools {
        fn default() -> Tools {
            Tools {
                pkgutil: "/usr/sbin/pkgutil".into(),
                codesign: "/usr/bin/codesign".into(),
                xip: "/usr/bin/xip".into(),
                free: change::free_bytes,
            }
        }
    }

    impl Tools {
        /// What `cmd` printed when it exited 0.
        fn run(&self, mut cmd: Command, name: &str) -> Result<String, Fail> {
            // pkgutil's words are read: they must not follow the user's language.
            cmd.env("LC_ALL", "C").env("LANG", "C");
            match run_command_said(cmd, name, &call_canceled, GRACE) {
                (Exec::Done, said) => Ok(said),
                (Exec::Failed { status, tail }, _) => Err(format!("{name}: {status}: {}", tail.trim()).into()),
                (Exec::Cancelled, _) => Err(Fail::Canceled),
            }
        }
    }

    impl Host for Tools {
        fn check_signature(&self, xip: &Path) -> Result<String, Fail> {
            let mut cmd = Command::new(&self.pkgutil);
            cmd.arg("--check-signature").arg(xip);
            self.run(cmd, "pkgutil")
        }

        fn verify_app(&self, app: &Path) -> Result<(), Fail> {
            let mut cmd = Command::new(&self.codesign);
            cmd.args(["--verify", "--deep", "--strict"]).arg(format!("-R={REQUIREMENT}")).arg(app);
            self.run(cmd, "codesign").map(drop)
        }

        fn stock_expand(&self, xip: &Path, into: &Path) -> Result<(), Fail> {
            let mut cmd = Command::new(&self.xip);
            // It expands into its working directory.
            cmd.arg("--expand").arg(xip).current_dir(into);
            self.run(cmd, "xip").map(drop)
        }

        fn stock_work(&self) -> Option<PathBuf> {
            // Seen with macOS 27's: it expands there and moves the app at its end, and one that is stopped cleans
            // nothing up. simee doesn't look into it: macOS asks the user before another program's data is read.
            let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())?;
            Some(home.join("Library/Group Containers/group.com.apple.xip.PKSignedContainer/PKSignedContainer-UnarchiveOperations"))
        }

        fn free(&self, dir: &Path) -> Option<u64> {
            (self.free)(dir)
        }

        fn flush(&self, app: &Path) -> Result<(), String> {
            rustix::fs::sync();
            // `F_FULLFSYNC` on macOS: the drive's own cache too.
            std::fs::File::open(app).and_then(|d| d.sync_all()).map_err(|e| format!("{}: {e}", app.display()))
        }

        fn canceled(&self) -> bool {
            call_canceled()
        }

        fn step(&self, phase: &str, done: u64, total: u64, message: &str) {
            call_step(phase, done, total, message);
        }
    }

    pub(crate) fn here(state: &Path, installed: &[Installed], i: &Install) -> Result<Value, String> {
        if !cfg!(target_os = "macos") {
            return Err(super::NOT_HERE.into());
        }
        sim_core::mounts::refuse(sim_core::mounts::PLACES)?;
        with(&Tools::default(), &apple::first_run_of, state, installed, i)
    }

    /// The license and first launch of an Xcode, by its developer directory.
    pub(crate) type FirstRun<'a> = &'a dyn Fn(&str) -> (Option<bool>, Option<bool>);

    pub(crate) fn with(
        host: &dyn Host,
        first_run: FirstRun<'_>,
        state: &Path,
        installed: &[Installed],
        i: &Install,
    ) -> Result<Value, String> {
        // The list as it was last fetched, however old: an install fetches nothing.
        let releases = std::fs::read_to_string(xcode_releases::cache_path(state)).ok().and_then(|t| xcode_releases::parse(&t).ok());
        let version = i.request.version;
        let outcome =
            run::install(host, &i.request, installed, &releases.unwrap_or_default()).map_err(|e| ended(&version.to_string(), e))?;
        let (app, mut out) = match outcome {
            Outcome::Already { app } => (app, json!({"action": "install", "status": "already_installed"})),
            Outcome::Installed(d) => {
                let mut out = json!({
                    "action": "install", "status": "installed", "build": d.build,
                    "xip": d.xip, "xip_bytes": d.xip_bytes, "sha256": d.sha256, "pinned": i.request.sha256.is_some(),
                    "signature": {"status": d.signature.status, "chain": d.signature.chain},
                    "backend_used": d.backend.as_str(), "release_checked": d.listed,
                });
                if let Some(why) = d.fallback {
                    out["fallback_reason"] = json!(why);
                }
                if let Some(dir) = d.leftover {
                    out["leftover"] = json!(dir);
                }
                (d.app, out)
            }
        };
        let app = app.display().to_string();
        let dir = format!("{app}/Contents/Developer");
        let (license, launched) = first_run(&dir);
        let needs_root = xcode_prepare::needs_root(license, launched);
        out["app"] = json!(app);
        out["version"] = json!(version.to_string());
        out["license_accepted"] = json!(license);
        out["first_launch_done"] = json!(launched);
        out["needs_root"] = json!(needs_root);
        out["next"] = json!(next(&app, &version.to_string(), needs_root));
        if i.pin {
            match xcode::xcode(state, Some(&app), false) {
                Ok(r) => out["simee_pin"] = r["pin"]["dir"].clone(),
                Err(e) => out["pin_error"] = json!(e),
            }
        }
        Ok(out)
    }

    /// What a call without an install answers.
    pub(crate) fn ended(version: &str, why: Fail) -> String {
        match why {
            Fail::Canceled => format!("canceled: Xcode {version} was not installed and what was written is removed"),
            Fail::Refused(why) => format!("Xcode {version} was not installed: {why}"),
            Fail::Leftover(why, dir) => format!(
                "{}; {} couldn't be removed: delete it, or the next install into that folder tries again",
                but(version, *why),
                dir.display()
            ),
            Fail::ToolLeftover(why, dir) => format!(
                "{}; Apple's `xip` may have left what it wrote, some GB, in {}: delete what is there when no other `xip` runs",
                but(version, *why),
                dir.display()
            ),
        }
    }

    /// [`ended`], followed by what is still there.
    fn but(version: &str, why: Fail) -> String {
        match why {
            Fail::Canceled => format!("canceled: Xcode {version} was not installed"),
            why => ended(version, why),
        }
    }

    /// What is left before this Xcode builds and runs simulators.
    fn next(app: &str, version: &str, needs_root: Option<bool>) -> String {
        let prepare = format!("simee tooling xcode prepare --xcode {version}");
        if needs_root == Some(false) {
            return "nothing: the license is accepted and the first launch is done".into();
        }
        if let Some(why) = xcode_prepare::elsewhere(app) {
            return format!("the license and the first launch need an administrator, and `{prepare}` makes no script for this one: {why}");
        }
        let left = if needs_root.is_none() { " (whether both are done couldn't be asked)" } else { "" };
        format!(
            "the license and the first launch need an administrator{left}: `{prepare}` says what is missing, and with `--print` prints the script that does it"
        )
    }
}

#[cfg(test)]
#[path = "xcode_install_tests.rs"]
mod tests;
