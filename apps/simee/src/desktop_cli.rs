//! `simee desktop` (#2082): opens the desktop window of this CLI's version. It runs the first of
//! a desktop beside `simee`, one fetched earlier into `<state dir>/desktop/<version>/`, or the
//! release's build, downloaded with the host's `curl`, checked against its `.sha256`, unpacked
//! with the host's `tar` into a temporary folder and renamed into place, so a half-done fetch is
//! never run. The first download goes through the tooling policy's download class. Not an API
//! method: it opens a window on the machine the CLI runs on. The rules are
//! `sim_core::desktop_fetch`'s.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use sim_core::desktop_fetch::{self as df, Approval, Step};
use sim_core::tooling_policy::Decision;

/// `simee desktop`'s arguments.
#[derive(clap::Args, Clone, Debug)]
pub struct DesktopArgs {
    /// Print the desktop that would run and where it came from; run and download nothing.
    #[arg(long, conflicts_with = "update")]
    pub path: bool,
    /// Download this version's desktop again, replacing the copy fetched earlier (a desktop
    /// installed beside simee is the package manager's, and still runs).
    #[arg(long)]
    pub update: bool,
    /// Agree to the download without a prompt. The tooling policy's `never` and a pin of
    /// `simee-desktop` still refuse.
    #[arg(long)]
    pub yes: bool,
    /// Arguments passed on to the desktop, after `--`.
    #[arg(last = true)]
    pub args: Vec<String>,
}

/// What this run knows about the host before it looks at the disk.
pub struct Ctx {
    pub version: String,
    pub target: &'static str,
    /// The running simee's directory, then the one its symlink resolves into.
    pub exe_dirs: Vec<PathBuf>,
    pub state_dir: Option<PathBuf>,
}

impl Ctx {
    pub fn current() -> Result<Ctx> {
        let target = df::host_target().map_err(anyhow::Error::msg)?;
        let mut exe_dirs = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            exe_dirs.extend(exe.parent().map(Path::to_path_buf));
            if let Some(dir) = exe.canonicalize().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
                exe_dirs.push(dir);
            }
        }
        Ok(Ctx { version: env!("CARGO_PKG_VERSION").to_owned(), target, exe_dirs, state_dir: sim_api::state_dir() })
    }
}

/// What `simee desktop` does to the host, so tests give it fakes.
pub trait Host {
    fn exists(&self, path: &Path) -> bool;
    /// The tooling policy's answer to downloading `simee-desktop` at `version`.
    fn decision(&self, version: &str) -> Decision;
    /// Whether a person can be asked (stdin is a terminal).
    fn interactive(&self) -> bool;
    /// Asks a yes/no question; `None` when nobody can be asked.
    fn ask(&mut self, question: &str) -> Result<Option<bool>>;
    /// Downloads `url` to the file `to` (failing on an HTTP error).
    fn download(&mut self, url: &str, to: &Path, quiet: bool) -> Result<()>;
    /// Unpacks the archive into the existing, empty directory `into`.
    fn unpack(&mut self, archive: &Path, into: &Path) -> Result<()>;
    /// Starts `program` detached and returns without waiting for it to exit.
    fn launch(&mut self, program: &Path, args: &[String]) -> Result<()>;
}

pub fn run(a: DesktopArgs, ctx: &Ctx, host: &mut dyn Host, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let candidates = df::candidates(&ctx.exe_dirs, ctx.state_dir.as_deref(), &ctx.version, ctx.target);
    let step = df::plan(&candidates, a.update, |p| host.exists(p));
    let asset = df::asset_name(&ctx.version, ctx.target);
    let url = df::asset_url(&ctx.version, &asset);
    if a.path {
        return match step {
            Step::Run(c) => {
                writeln!(out, "{}", c.path.display())?;
                writeln!(err, "simee: the desktop {}", c.source.describe())?;
                Ok(())
            }
            Step::Fetch => {
                let dest = ctx.state_dir.as_deref().map(|s| df::fetched_dir(s, &ctx.version).display().to_string());
                bail!(
                    "no simee {} desktop installed: `simee desktop` downloads {url}{}",
                    ctx.version,
                    dest.map(|d| format!(" into {d}")).unwrap_or_default()
                )
            }
        };
    }
    let entry = match step {
        Step::Run(c) => {
            writeln!(err, "simee: opening {} ({})", c.path.display(), c.source.describe())?;
            c.path
        }
        Step::Fetch => {
            let entry = fetch(&a, ctx, host, err, &asset, &url)?;
            writeln!(err, "simee: opening {} (fetched from {url})", entry.display())?;
            entry
        }
    };
    let (program, args) = df::launch_command(&entry, &a.args);
    host.launch(&program, &args)
}

/// Removed when dropped: a fetch that fails leaves nothing behind.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Temporary folders of fetches that died more than a day ago.
fn prune_stale(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let old =
            e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 24 * 3600);
        if old && e.file_name().to_string_lossy().starts_with(".fetch-") {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Asks the policy (and the person), downloads the asset and its checksum into a temporary
/// folder under `<state dir>/desktop/`, checks it, unpacks it and renames it into
/// `<state dir>/desktop/<version>/`. Returns what to run.
fn fetch(a: &DesktopArgs, ctx: &Ctx, host: &mut dyn Host, err: &mut dyn Write, asset: &str, url: &str) -> Result<PathBuf> {
    let state = ctx
        .state_dir
        .as_deref()
        .context("no state directory to download the desktop into: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
    match df::approval(host.decision(&ctx.version), a.yes, host.interactive()) {
        Approval::Go => {}
        Approval::Refuse(why) => bail!("{why}"),
        Approval::Ask(note) => {
            if let Some(note) = note {
                writeln!(err, "simee: {note}")?;
            }
            let dest = df::fetched_dir(state, &ctx.version);
            let q = format!("Download the simee {} desktop from {url} into {}?", ctx.version, dest.display());
            if host.ask(&q)? != Some(true) {
                bail!("not downloaded: `simee desktop --yes` agrees without a prompt");
            }
        }
    }
    let root = state.join(df::DIR);
    std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
    prune_stale(&root);
    let tmp = TempDir(root.join(format!(".fetch-{}-{}", ctx.version, std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    std::fs::create_dir(&tmp.0).with_context(|| format!("creating {}", tmp.0.display()))?;

    let archive = tmp.0.join(asset);
    let sums = tmp.0.join(format!("{asset}.sha256"));
    writeln!(err, "simee: downloading {url}")?;
    host.download(url, &archive, false)?;
    host.download(&format!("{url}.sha256"), &sums, true)?;
    let text = std::fs::read_to_string(&sums).with_context(|| format!("reading {}", sums.display()))?;
    let want = df::parse_sha256(&text, asset).map_err(anyhow::Error::msg)?;
    let got = df::sha256_hex(std::fs::File::open(&archive).with_context(|| format!("opening {}", archive.display()))?)?;
    if got != want {
        bail!("{asset}'s SHA-256 is {got} but the release says {want}: not unpacked, nothing kept");
    }

    let unpacked = tmp.0.join("unpacked");
    std::fs::create_dir(&unpacked)?;
    host.unpack(&archive, &unpacked)?;
    let name = df::archive_entry(ctx.target);
    if !host.exists(&unpacked.join(name)) {
        bail!("{asset} has no {name} at its top level: not installed");
    }
    let dest = df::fetched_dir(state, &ctx.version);
    if dest.exists() {
        // `--update`, or a folder without the desktop in it: the old copy goes once the new one
        // is in place (with the temporary folder).
        std::fs::rename(&dest, tmp.0.join("previous")).with_context(|| format!("moving the old {} aside", dest.display()))?;
    }
    if let Err(e) = std::fs::rename(&unpacked, &dest) {
        // Another `simee desktop` finished the same fetch first: run its copy.
        if !host.exists(&dest.join(name)) {
            return Err(e).with_context(|| format!("moving the desktop into {}", dest.display()));
        }
    }
    Ok(dest.join(name))
}

/// The host's own copy of a system tool: macOS's in `/usr/bin`; on Windows, `tar` is the
/// system's bsdtar (`%SystemRoot%\System32\tar.exe`, which reads zip; Git's GNU tar doesn't);
/// elsewhere the `PATH`'s.
fn system_tool(name: &str) -> PathBuf {
    if cfg!(target_os = "macos") {
        return Path::new("/usr/bin").join(name);
    }
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        let p = sim_core::exe::in_dir(&Path::new(&root).join("System32"), name, sim_core::exe::Os::HOST);
        if p.is_file() {
            return p;
        }
    }
    sim_core::exe::find(name).unwrap_or_else(|| PathBuf::from(sim_core::exe::file_name(name, sim_core::exe::Os::HOST)))
}

/// The real host: curl, tar, the terminal and a detached child.
pub struct System<'a> {
    pub ask: &'a mut dyn FnMut(&str) -> Result<Option<bool>>,
}

impl Host for System<'_> {
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn decision(&self, version: &str) -> Decision {
        sim_api::download_decision(df::ITEM, version)
    }

    fn interactive(&self) -> bool {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal()
    }

    fn ask(&mut self, question: &str) -> Result<Option<bool>> {
        (self.ask)(question)
    }

    fn download(&mut self, url: &str, to: &Path, quiet: bool) -> Result<()> {
        let curl = system_tool("curl");
        let mut cmd = std::process::Command::new(&curl);
        cmd.args(["-fL", "--retry", "3", "--proto", "=https", "--proto-redir", "=https", "-o"]).arg(to).arg(url);
        if quiet {
            cmd.arg("-sS");
        }
        let status = cmd.status().with_context(|| format!("running {}", curl.display()))?;
        if !status.success() {
            bail!("downloading {url} failed ({status})");
        }
        Ok(())
    }

    fn unpack(&mut self, archive: &Path, into: &Path) -> Result<()> {
        let tar = system_tool("tar");
        let status = std::process::Command::new(&tar)
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(into)
            .status()
            .with_context(|| format!("running {}", tar.display()))?;
        if !status.success() {
            bail!("unpacking {} failed ({status})", archive.display());
        }
        Ok(())
    }

    fn launch(&mut self, program: &Path, args: &[String]) -> Result<()> {
        use sim_core::hostfs::CommandExt as _;
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if program.ends_with("open") {
            // Launch Services starts the app; `open` itself returns at once.
            let status = cmd.status().with_context(|| format!("running {}", program.display()))?;
            if !status.success() {
                bail!("{} {} failed ({status})", program.display(), args.join(" "));
            }
            return Ok(());
        }
        if let Some(dir) = program.parent() {
            cmd.current_dir(dir);
        }
        // Its own process group: a Ctrl-C in this terminal doesn't close the window.
        cmd.process_group(0);
        sim_core::hostfs::own_console_group(&mut cmd);
        cmd.spawn().with_context(|| format!("starting {}", program.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = "9.8.7";
    const TARGET: &str = "x86_64-unknown-linux-gnu";

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("simee-desktop-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("tmp");
        d
    }

    /// A host with no network: downloads write `archive` (and its checksum, or `sha` when set),
    /// unpacking writes the desktop's file unless `empty_archive`.
    struct Fake {
        decision: Decision,
        interactive: bool,
        answer: Option<bool>,
        sha: Option<String>,
        empty_archive: bool,
        asked: Vec<String>,
        downloads: Vec<String>,
        launched: Vec<(PathBuf, Vec<String>)>,
    }

    const ARCHIVE: &[u8] = b"pretend tar.gz";

    impl Fake {
        fn new(decision: Decision) -> Fake {
            Fake {
                decision,
                interactive: false,
                answer: None,
                sha: None,
                empty_archive: false,
                asked: vec![],
                downloads: vec![],
                launched: vec![],
            }
        }
    }

    impl Host for Fake {
        fn exists(&self, path: &Path) -> bool {
            path.exists()
        }
        fn decision(&self, _: &str) -> Decision {
            self.decision.clone()
        }
        fn interactive(&self) -> bool {
            self.interactive
        }
        fn ask(&mut self, q: &str) -> Result<Option<bool>> {
            self.asked.push(q.to_owned());
            Ok(self.answer)
        }
        fn download(&mut self, url: &str, to: &Path, _: bool) -> Result<()> {
            self.downloads.push(url.to_owned());
            if url.ends_with(".sha256") {
                let asset = df::asset_name(VERSION, TARGET);
                let sha = self.sha.clone().unwrap_or_else(|| df::sha256_hex(ARCHIVE).expect("ok"));
                std::fs::write(to, format!("{sha}  {asset}\n"))?;
            } else {
                std::fs::write(to, ARCHIVE)?;
            }
            Ok(())
        }
        fn unpack(&mut self, _: &Path, into: &Path) -> Result<()> {
            if !self.empty_archive {
                std::fs::write(into.join("simee-desktop"), b"new")?;
            }
            Ok(())
        }
        fn launch(&mut self, program: &Path, args: &[String]) -> Result<()> {
            self.launched.push((program.to_path_buf(), args.to_vec()));
            Ok(())
        }
    }

    fn ctx(root: &Path) -> Ctx {
        Ctx { version: VERSION.into(), target: TARGET, exe_dirs: vec![root.join("bin")], state_dir: Some(root.join("state")) }
    }

    fn args(update: bool, yes: bool) -> DesktopArgs {
        DesktopArgs { path: false, update, yes, args: vec!["--scene".into(), "demo".into()] }
    }

    fn go(a: DesktopArgs, root: &Path, host: &mut Fake) -> (Result<()>, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let r = run(a, &ctx(root), host, &mut out, &mut err);
        (r, String::from_utf8(out).expect("ok"), String::from_utf8(err).expect("ok"))
    }

    fn fetched(root: &Path) -> PathBuf {
        root.join("state/desktop").join(VERSION).join("simee-desktop")
    }

    /// Nothing but the version's folder is left under `<state>/desktop/`.
    fn no_leftovers(root: &Path) -> bool {
        std::fs::read_dir(root.join("state/desktop")).map_or(true, |d| d.flatten().all(|e| e.file_name() == VERSION))
    }

    #[test]
    fn a_desktop_beside_simee_runs_without_a_download() {
        let root = tmp("beside");
        std::fs::create_dir_all(root.join("bin")).expect("ok");
        std::fs::write(root.join("bin/simee-desktop"), b"x").expect("ok");
        let mut host = Fake::new(Decision::Refuse("never".into()));
        let (r, _, err) = go(args(true, false), &root, &mut host);
        r.expect("ok");
        assert!(host.downloads.is_empty());
        assert_eq!(host.launched, vec![(root.join("bin/simee-desktop"), vec!["--scene".to_owned(), "demo".to_owned()])]);
        assert!(err.contains("installed beside simee"), "{err}");

        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(DesktopArgs { path: true, ..args(false, false) }, &ctx(&root), &mut host, &mut out, &mut err).expect("ok");
        assert_eq!(String::from_utf8(out).expect("ok").trim(), root.join("bin/simee-desktop").display().to_string());
        assert_eq!(host.launched.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_desktop_is_asked_for_checked_unpacked_and_run() {
        let root = tmp("fetch");
        let mut host = Fake::new(Decision::Ask(None));
        host.interactive = true;
        host.answer = Some(true);
        let (r, _, err) = go(args(false, false), &root, &mut host);
        r.expect("ok");
        let asset = df::asset_name(VERSION, TARGET);
        let url = df::asset_url(VERSION, &asset);
        assert_eq!(host.downloads, vec![url.clone(), format!("{url}.sha256")]);
        assert_eq!(host.asked.len(), 1);
        assert!(host.asked[0].contains(&url), "{:?}", host.asked);
        assert_eq!(host.launched[0].0, fetched(&root));
        assert!(err.contains("fetched from"), "{err}");
        assert!(no_leftovers(&root));

        // The next run finds it and downloads nothing; --update downloads it again in place.
        let mut again = Fake::new(Decision::Ask(None));
        go(args(false, false), &root, &mut again).0.expect("ok");
        assert!(again.downloads.is_empty() && again.asked.is_empty());
        assert_eq!(again.launched[0].0, fetched(&root));
        std::fs::write(fetched(&root), b"old").expect("ok");
        let mut update = Fake::new(Decision::Allow);
        go(args(true, false), &root, &mut update).0.expect("ok");
        assert_eq!(update.downloads.len(), 2);
        assert_eq!(std::fs::read(fetched(&root)).expect("ok"), b"new");
        assert!(no_leftovers(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nobody_to_ask_refuses_with_the_command_that_allows_it() {
        let root = tmp("refuse");
        let mut host = Fake::new(Decision::Ask(None));
        let (r, _, _) = go(args(false, false), &root, &mut host);
        let e = r.expect_err("fails").to_string();
        assert!(e.contains("simee desktop --yes"), "{e}");
        assert!(host.downloads.is_empty() && host.launched.is_empty());

        let mut no = Fake::new(Decision::Ask(None));
        no.interactive = true;
        no.answer = Some(false);
        assert!(go(args(false, false), &root, &mut no).0.is_err());
        assert!(no.downloads.is_empty());

        let mut never = Fake::new(Decision::Refuse("policy: download is `never`".into()));
        assert!(go(args(false, true), &root, &mut never).0.expect_err("fails").to_string().contains("`never`"));
        assert!(never.downloads.is_empty());

        let mut yes = Fake::new(Decision::Ask(None));
        go(args(false, true), &root, &mut yes).0.expect("ok");
        assert_eq!(yes.launched[0].0, fetched(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_bad_checksum_or_archive_leaves_nothing_to_run() {
        let root = tmp("bad");
        let mut host = Fake::new(Decision::Allow);
        host.sha = Some("0".repeat(64));
        let e = go(args(false, false), &root, &mut host).0.expect_err("fails").to_string();
        assert!(e.contains("SHA-256"), "{e}");
        assert!(!fetched(&root).exists() && host.launched.is_empty() && no_leftovers(&root));

        let mut empty = Fake::new(Decision::Allow);
        empty.empty_archive = true;
        let e = go(args(false, false), &root, &mut empty).0.expect_err("fails").to_string();
        assert!(e.contains("has no simee-desktop"), "{e}");
        assert!(!fetched(&root).exists() && no_leftovers(&root));

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let e = run(DesktopArgs { path: true, ..args(false, false) }, &ctx(&root), &mut empty, &mut out, &mut err)
            .expect_err("fails")
            .to_string();
        assert!(e.contains("downloads https://github.com/kaeawc/simee/releases/download/v9.8.7/"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
