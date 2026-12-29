//! `simee service install|uninstall` (#4280): the launchd daemon or systemd unit that runs `simee
//! serve` or `simee mcp` with a host config, written where the system looks for it and started.
//! The unit's text is `sim_core::host_service`'s. simee never calls sudo: without the rights to
//! the unit's directory it says so and changes nothing.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use sim_core::host_service::{Command, Manager, Unit, name, path};

#[derive(clap::Subcommand, Clone, Debug)]
pub enum ServiceAction {
    /// Write the unit and start it: at boot from then on, and again whenever it dies.
    Install {
        #[command(flatten)]
        unit: Which,
        /// The account the service runs as (default: who ran sudo, else you; root only when named).
        #[arg(long)]
        user: Option<String>,
        /// The host config (docs/farm.md "A host service").
        #[arg(long, value_name = "PATH", default_value = crate::host_cli::DEFAULT_PATH)]
        config: PathBuf,
        /// More arguments for the server, after `--`: `-- --log-format json`.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Stop the service and remove its unit. Devices, pools and the state directory stay.
    Uninstall {
        #[command(flatten)]
        unit: Which,
    },
}

#[derive(clap::Args, Clone, Debug)]
pub struct Which {
    /// A macOS LaunchDaemon, in /Library/LaunchDaemons.
    #[arg(long, required_unless_present = "systemd", conflicts_with = "systemd")]
    launchd: bool,
    /// A Linux systemd system unit, in /etc/systemd/system.
    #[arg(long)]
    systemd: bool,
    /// The server it runs: `serve` (the socket API) or `mcp` (MCP over HTTP and `GET /readyz`,
    /// with `mcp.http` in the file).
    #[arg(long, value_name = "COMMAND", value_parser = ["serve", "mcp"], default_value = "serve")]
    command: String,
    /// Work under DIR in place of `/`, for an image being built: files only, nothing is started or stopped.
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,
    /// Print the unit, or what would be removed, and change nothing.
    #[arg(long)]
    dry_run: bool,
}

impl Which {
    fn manager(&self) -> Manager {
        if self.systemd { Manager::Systemd } else { Manager::Launchd }
    }

    fn command(&self) -> Command {
        if self.command == "mcp" { Command::Mcp } else { Command::Serve }
    }

    /// The unit's file, under `--root`.
    fn file(&self) -> PathBuf {
        let path = path(self.manager(), self.command());
        match &self.root {
            Some(root) => root.join(path.strip_prefix("/").unwrap_or(&path)),
            None => path,
        }
    }

    /// Refuses a service manager this host doesn't have, unless only files are written.
    fn check_host(&self) -> Result<()> {
        let (here, what) = match self.manager() {
            Manager::Launchd => (cfg!(target_os = "macos"), "--launchd is for macOS"),
            Manager::Systemd => (cfg!(target_os = "linux"), "--systemd is for Linux"),
        };
        if !here && self.root.is_none() && !self.dry_run {
            bail!("{what}: use --dry-run to print the unit, or --root DIR to write it for another host");
        }
        Ok(())
    }

    /// Runs the service manager's commands, unless `--root` has only files written. One that may
    /// fail (stopping a service that isn't loaded) is not `needed`.
    fn manage(&self, steps: &[(bool, Vec<String>)]) -> Result<()> {
        if self.root.is_some() {
            return Ok(());
        }
        for (needed, argv) in steps {
            let shown = argv.join(" ");
            let mut cmd = std::process::Command::new(&argv[0]);
            let run = cmd.args(&argv[1..]).output().with_context(|| format!("running {shown}"))?;
            if *needed && !run.status.success() {
                bail!("`{shown}` failed: {}", String::from_utf8_lossy(&run.stderr).trim());
            }
        }
        Ok(())
    }

    fn step(&self, needed: bool, line: &str) -> (bool, Vec<String>) {
        (needed, line.split(' ').map(str::to_owned).collect())
    }

    fn start(&self) -> Vec<(bool, Vec<String>)> {
        match self.manager() {
            Manager::Systemd => {
                let unit = name(self.command());
                vec![self.step(true, "systemctl daemon-reload"), self.step(true, &format!("systemctl enable --now {unit}"))]
            }
            Manager::Launchd => {
                let file = self.file();
                vec![self.unload(), self.step(true, &format!("launchctl bootstrap system {}", file.display()))]
            }
        }
    }

    fn unload(&self) -> (bool, Vec<String>) {
        let file = self.file();
        let label = file.file_stem().unwrap_or_default().to_string_lossy();
        self.step(false, &format!("launchctl bootout system/{label}"))
    }
}

/// Names the missing right when `e` is one.
fn rights(e: std::io::Error, file: &Path) -> anyhow::Error {
    if e.kind() == ErrorKind::PermissionDenied {
        return anyhow::anyhow!(
            "no right to change {}: a system service needs root, and simee never calls sudo. Run this command as root, or see --dry-run",
            file.display()
        );
    }
    anyhow::Error::from(e).context(format!("changing {}", file.display()))
}

/// The account to run as: `--user`, else who ran sudo, else the one running this. Root only when
/// `--user` names it.
fn account(named: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Result<String> {
    if let Some(user) = named {
        return Ok(user.to_owned());
    }
    ["SUDO_USER", "USER"]
        .into_iter()
        .filter_map(env)
        .find(|u| !u.is_empty() && u != "root")
        .context("which account should the service run as? Name it with --user (root too, if you mean it)")
}

/// `user`'s home as the directory service has it (launchd sets no `HOME` for a daemon).
fn home(user: &str) -> PathBuf {
    let read = || {
        let out = std::process::Command::new("/usr/bin/dscl")
            .args([".", "-read", &format!("/Users/{user}"), "NFSHomeDirectory"])
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        text.trim().strip_prefix("NFSHomeDirectory:").map(|h| PathBuf::from(h.trim()))
    };
    cfg!(target_os = "macos").then(read).flatten().unwrap_or_else(|| Path::new("/Users").join(user))
}

fn write_unit(file: &Path, text: &str) -> std::io::Result<()> {
    std::fs::write(file, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644))?;
    }
    Ok(())
}

/// Makes `file` if it isn't there and gives it to `uid`, with what it holds: the log of a daemon that is not root.
#[cfg(unix)]
fn give_log(file: &Path, uid: u32) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let log = std::fs::OpenOptions::new().create(true).append(true).mode(0o640).open(file)?;
    std::os::unix::fs::fchown(&log, Some(uid), None)
}

/// `user`'s number, as `id` has it: an account that doesn't exist is an error before anything is written.
#[cfg(unix)]
fn uid(user: &str) -> Result<u32> {
    let run = std::process::Command::new("/usr/bin/id").args(["-u", user]).output().context("running id")?;
    if !run.status.success() {
        bail!("no account {user} on this machine: {}", String::from_utf8_lossy(&run.stderr).trim());
    }
    String::from_utf8_lossy(&run.stdout).trim().parse().with_context(|| format!("the number of account {user}"))
}

/// The daemon's log, which its user can't create. Under `--root` the account need not exist, so none is made.
#[cfg(unix)]
fn prepare_log(which: &Which, user: &str) -> Result<()> {
    if which.manager() == Manager::Launchd && which.root.is_none() {
        let log = sim_core::host_service::launchd_log(which.command());
        give_log(&log, uid(user)?).map_err(|e| rights(e, &log))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn prepare_log(_: &Which, _: &str) -> Result<()> {
    Ok(())
}

pub fn run(action: &ServiceAction, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    match action {
        ServiceAction::Install { unit: which, user, config, args } => {
            which.check_host()?;
            let user = account(user.as_deref(), |k| std::env::var(k).ok())?;
            let unit = Unit {
                command: which.command(),
                manager: which.manager(),
                exe: std::env::current_exe().context("finding simee's own path")?,
                config: std::path::absolute(config).context("the config's path")?,
                home: (which.manager() == Manager::Launchd).then(|| home(&user)),
                user,
                args: args.clone(),
            };
            let text = unit.render().map_err(anyhow::Error::msg)?;
            let checked = crate::host_cli::load(&unit.config);
            if which.dry_run {
                if let Err(e) = checked {
                    writeln!(err, "simee: installing would refuse this config: {e:#}")?;
                }
                write!(out, "{text}")?;
                return Ok(());
            }
            checked?;
            let file = which.file();
            if which.root.is_some()
                && let Some(dir) = file.parent()
            {
                std::fs::create_dir_all(dir).map_err(|e| rights(e, dir))?;
            }
            prepare_log(which, &unit.user)?;
            write_unit(&file, &text).map_err(|e| rights(e, &file))?;
            writeln!(out, "wrote {}", file.display())?;
            which.manage(&which.start())?;
            if which.root.is_none() {
                writeln!(out, "started as {}", unit.user)?;
            }
        }
        ServiceAction::Uninstall { unit: which } => {
            which.check_host()?;
            let file = which.file();
            if which.dry_run {
                writeln!(out, "would stop the service and remove {}", file.display())?;
                return Ok(());
            }
            // Asked before the service is stopped: without the right to the file nothing happens.
            match std::fs::OpenOptions::new().append(true).open(&file) {
                Err(e) if e.kind() == ErrorKind::NotFound => bail!("not installed: {} doesn't exist", file.display()),
                opened => drop(opened.map_err(|e| rights(e, &file))?),
            }
            let systemd = which.manager() == Manager::Systemd;
            which.manage(&[if systemd {
                which.step(true, &format!("systemctl disable --now {}", name(which.command())))
            } else {
                which.unload()
            }])?;
            std::fs::remove_file(&file).map_err(|e| rights(e, &file))?;
            if systemd {
                which.manage(&[which.step(true, "systemctl daemon-reload")])?;
            }
            writeln!(out, "removed {}", file.display())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_account_is_never_root_by_default() {
        let env = |sudo: &'static str, user: &'static str| {
            move |k: &str| Some(if k == "SUDO_USER" { sudo } else { user }.to_owned()).filter(|v| !v.is_empty())
        };
        assert_eq!(account(None, env("ann", "root")).unwrap(), "ann");
        assert_eq!(account(None, env("", "bo")).unwrap(), "bo");
        assert!(account(None, env("", "root")).unwrap_err().to_string().contains("--user"));
        assert_eq!(account(Some("root"), env("ann", "ann")).unwrap(), "root");
    }

    #[test]
    fn one_service_manager_is_named() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            _action: ServiceAction,
        }
        let ok = |args: &[&str]| Cli::try_parse_from(["service"].iter().chain(args)).is_ok();
        assert!(ok(&["install", "--launchd", "--dry-run", "--", "--no-auth"]) && ok(&["uninstall", "--systemd", "--command", "mcp"]));
        assert!(!ok(&["install"]) && !ok(&["install", "--launchd", "--systemd"]) && !ok(&["install", "--systemd", "--command", "ui"]));
    }

    /// Under a temporary root: files only, so no service manager is asked anything.
    #[cfg(unix)]
    #[test]
    fn install_and_uninstall_write_and_remove_one_file_under_a_root() {
        let root = sim_core::scratch::Scratch::new("service");
        std::fs::create_dir_all(&root).unwrap();
        let config = root.join("host.toml");
        std::fs::write(&config, "[mcp]\nhttp = \"127.0.0.1:8377\"\n").unwrap();
        for (launchd, at) in [(true, "Library/LaunchDaemons/dev.simee.mcp.plist"), (false, "etc/systemd/system/simee-mcp.service")] {
            let which = Which { launchd, systemd: !launchd, command: "mcp".into(), root: Some(root.to_path_buf()), dry_run: false };
            let install = |dry_run: bool, config: &Path| ServiceAction::Install {
                unit: Which { dry_run, ..which.clone() },
                user: Some("simee".into()),
                config: config.to_owned(),
                args: vec!["--no-auth".into()],
            };
            let uninstall = ServiceAction::Uninstall { unit: which.clone() };
            let file = root.join(at);
            let go = |a: &ServiceAction| {
                let (mut out, mut err) = (Vec::new(), Vec::new());
                run(a, &mut out, &mut err).map(|()| (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
            };
            let (printed, _) = go(&install(true, &config)).unwrap();
            assert!(printed.contains(config.to_str().unwrap()) && printed.contains("--no-auth"), "{printed}");
            assert!(!file.exists(), "a dry run writes nothing");
            assert!(go(&install(true, &root.join("none.toml"))).unwrap().1.contains("would refuse"));
            assert!(go(&install(false, &root.join("none.toml"))).is_err(), "no config, no unit");
            assert!(!file.exists());

            go(&install(false, &config)).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), printed);
            go(&uninstall).unwrap();
            assert!(!file.exists());
            assert!(go(&uninstall).unwrap_err().to_string().contains("not installed"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_daemons_log_is_made_for_its_user_and_an_old_one_kept() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = sim_core::scratch::Scratch::new("service-log");
        std::fs::create_dir_all(&dir).unwrap();
        let (log, me) = (dir.join("simee-serve.log"), std::fs::metadata(&*dir).unwrap().uid());
        give_log(&log, me).unwrap();
        let made = std::fs::metadata(&log).unwrap();
        assert_eq!((made.uid(), made.mode() & 0o007, made.len()), (me, 0, 0));
        std::fs::write(&log, "before\n").unwrap();
        give_log(&log, me).unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "before\n");
        assert_eq!(uid("root").unwrap(), 0);
        assert!(uid("no-such-account").unwrap_err().to_string().contains("no account no-such-account"));
    }

    #[test]
    fn a_missing_right_is_said_with_no_sudo() {
        let e = rights(ErrorKind::PermissionDenied.into(), Path::new("/etc/x.service")).to_string();
        assert!(e.contains("needs root") && e.contains("never calls sudo"), "{e}");
    }
}
