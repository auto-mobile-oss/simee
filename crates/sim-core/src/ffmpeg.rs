//! The host's `ffmpeg`, which the recorder and player run as a subprocess (#1031, #1047).
//!
//! simee doesn't ship or download one: it uses the user's own install (their licence choice).
//! [`locate`] finds it, an explicit `SIMEE_FFMPEG` path first, else `PATH` by [`crate::exe`]'s rules
//! (so `ffmpeg.exe` on Windows); [`probe`] runs it once for its version and encoders and
//! [`status`] caches what it learned per path. A recording works without ffmpeg (its segments stay
//! H.264, `transcode_off`); only the transcode and save steps need it, and [`Status::require`] is
//! the error they give when it is missing or lacks an encoder, with [`install_hint_for`] for the host.
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// The variable that names the `ffmpeg` to use, ahead of `PATH`.
pub const ENV: &str = "SIMEE_FFMPEG";
/// The video encoder the transcode needs.
pub const VIDEO_ENCODER: &str = "libvpx-vp9";
/// The audio encoders the transcode accepts, best first: `libopus`, else ffmpeg's own `opus`.
pub const AUDIO_ENCODERS: [&str; 2] = ["libopus", "opus"];

/// Where a binary came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The path `SIMEE_FFMPEG` names.
    Env,
    /// Found on `PATH`.
    Path,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Env => "env",
            Origin::Path => "path",
        }
    }
}

/// Finds the binary: `explicit` (the value of [`ENV`]) when set and non-empty, and then only it (a
/// path that doesn't work is reported, not quietly replaced by another ffmpeg), else `on_path`.
pub fn locate_with(explicit: Option<OsString>, on_path: impl FnOnce() -> Option<PathBuf>) -> Option<(PathBuf, Origin)> {
    match explicit.filter(|p| !p.is_empty()) {
        Some(p) => Some((PathBuf::from(p), Origin::Env)),
        None => on_path().map(|p| (p, Origin::Path)),
    }
}

/// [`locate_with`] on this process's environment.
pub fn locate() -> Option<(PathBuf, Origin)> {
    locate_with(std::env::var_os(ENV), || crate::exe::find("ffmpeg"))
}

/// What `ffmpeg -version` and `-encoders` said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub path: PathBuf,
    pub origin: Origin,
    /// `7.1`, `n7.1.1`, `N-117600-g1234` or whatever follows `ffmpeg version`.
    pub version: String,
    /// Which of the encoders the transcode needs it has: [`VIDEO_ENCODER`] and the first of
    /// [`AUDIO_ENCODERS`] present.
    pub video: bool,
    pub audio: Option<&'static str>,
}

impl Report {
    /// The encoders the transcode needs that this build lacks, as written for a person.
    pub fn missing(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.video {
            out.push(VIDEO_ENCODER.to_owned());
        }
        if self.audio.is_none() {
            out.push(AUDIO_ENCODERS.join(" or "));
        }
        out
    }

    /// Whether it can do the transcode.
    pub fn usable(&self) -> bool {
        self.video && self.audio.is_some()
    }
}

/// The version `ffmpeg -version`'s first line gives (`ffmpeg version 7.1 Copyright ...`).
pub fn parse_version(output: &str) -> Option<String> {
    let line = output.lines().find(|l| l.trim_start().starts_with("ffmpeg version"))?;
    line.trim_start().strip_prefix("ffmpeg version")?.split_whitespace().next().map(str::to_owned)
}

/// The encoder names `ffmpeg -hide_banner -encoders` lists: after the header's `------` line, each
/// row is six flag characters and the name.
pub fn parse_encoders(output: &str) -> BTreeSet<String> {
    let mut rows = output.lines().skip_while(|l| l.trim() != "------");
    rows.next();
    rows.filter_map(|l| {
        let mut words = l.split_whitespace();
        let flags = words.next()?;
        (flags.len() == 6 && flags.chars().all(|c| c.is_ascii_alphabetic() || c == '.')).then(|| words.next().map(str::to_owned)).flatten()
    })
    .collect()
}

/// A [`Report`] from the two outputs, or why they aren't ffmpeg's.
pub fn report(path: &Path, origin: Origin, version_output: &str, encoders_output: &str) -> Result<Report, String> {
    let version = parse_version(version_output)
        .ok_or_else(|| format!("{} didn't answer `-version` as ffmpeg does, so it isn't used", path.display()))?;
    let encoders = parse_encoders(encoders_output);
    let audio = AUDIO_ENCODERS.into_iter().find(|e| encoders.contains(*e));
    Ok(Report { path: path.to_path_buf(), origin, version, video: encoders.contains(VIDEO_ENCODER), audio })
}

/// Runs `path -version` and `path -hide_banner -encoders`.
pub fn probe(path: &Path, origin: Origin) -> Result<Report, String> {
    let run = |args: &[&str]| -> Result<String, String> {
        let out = Command::new(path)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|e| format!("can't run {}: {e}", path.display()))?;
        if !out.status.success() {
            return Err(format!("`{} {}` exited with {}", path.display(), args.join(" "), out.status));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let version = run(&["-hide_banner", "-version"])?;
    let encoders = run(&["-hide_banner", "-encoders"])?;
    report(path, origin, &version, &encoders)
}

/// What the host has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Probed: it runs. It may still lack an encoder ([`Report::missing`]).
    Found(Report),
    /// No ffmpeg: nothing on `PATH`, or the `SIMEE_FFMPEG` path doesn't work (`why`).
    Missing { why: String },
}

impl Status {
    /// The working report, or the error a step that needs ffmpeg gives: what is missing and how
    /// to install it, and that the recording itself is unaffected.
    pub fn require(&self) -> Result<&Report, String> {
        match self {
            Status::Found(r) if r.usable() => Ok(r),
            Status::Found(r) => Err(format!(
                "ffmpeg {} at {} lacks the {} encoder{} the transcode needs; {}. The recording is kept as H.264 meanwhile",
                r.version,
                r.path.display(),
                r.missing().join(" and the "),
                if r.missing().len() > 1 { "s" } else { "" },
                install_hint_for(std::env::consts::OS),
            )),
            Status::Missing { why } => {
                Err(format!("{why}; {}. The recording is kept as H.264 meanwhile", install_hint_for(std::env::consts::OS)))
            }
        }
    }
}

/// How to install an ffmpeg with libvpx and libopus on `os` (a `std::env::consts::OS` value).
pub fn install_hint_for(os: &str) -> String {
    let how = match os {
        "macos" => "`brew install ffmpeg`",
        "windows" => "`winget install ffmpeg`",
        _ => "`apt install ffmpeg` (or your distribution's package)",
    };
    format!("install ffmpeg with {how}, or point {ENV} at one")
}

/// [`status_with`] on this process's environment, probing a path once and keeping what it said.
/// A missing ffmpeg isn't cached: installing one takes effect on the next call.
pub fn status() -> Status {
    static CACHE: OnceLock<Mutex<Vec<Report>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    status_with(locate(), |path, origin| {
        let mut seen = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = seen.iter().find(|r| r.path == path && r.origin == origin) {
            return Ok(r.clone());
        }
        let r = probe(path, origin)?;
        seen.push(r.clone());
        Ok(r)
    })
}

/// The status for a located binary, `probe` doing the work.
pub fn status_with(located: Option<(PathBuf, Origin)>, probe: impl FnOnce(&Path, Origin) -> Result<Report, String>) -> Status {
    match located {
        None => Status::Missing { why: format!("ffmpeg isn't installed (none on PATH, and {ENV} isn't set)") },
        Some((path, origin)) => match probe(&path, origin) {
            Ok(r) => Status::Found(r),
            Err(why) => Status::Missing { why: format!("{why} ({})", if origin == Origin::Env { ENV } else { "PATH" }) },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = "ffmpeg version 7.1.1 Copyright (c) 2000-2025 the FFmpeg developers\nbuilt with clang\n";
    const ENCODERS: &str = "Encoders:\n V..... = Video\n A..... = Audio\n ------\n V....D libvpx-vp9           libvpx VP9 (codec vp9)\n A....D libopus              libopus Opus (codec opus)\n A....D aac                  AAC\n";

    fn path() -> PathBuf {
        PathBuf::from("/usr/bin/ffmpeg")
    }

    #[test]
    fn locate_prefers_the_explicit_path_and_only_it() {
        let on_path = || Some(PathBuf::from("/bin/ffmpeg"));
        assert_eq!(locate_with(Some("/opt/ff".into()), on_path), Some((PathBuf::from("/opt/ff"), Origin::Env)));
        assert_eq!(locate_with(None, on_path), Some((PathBuf::from("/bin/ffmpeg"), Origin::Path)));
        assert_eq!(locate_with(Some("".into()), on_path), Some((PathBuf::from("/bin/ffmpeg"), Origin::Path)), "empty is unset");
        assert_eq!(locate_with(None, || None), None);
        let never = || -> Option<PathBuf> { panic!("PATH isn't searched when a path is given") };
        assert!(locate_with(Some("/opt/ff".into()), never).is_some());
    }

    #[test]
    fn version_and_encoders_are_read_from_ffmpegs_output() {
        assert_eq!(parse_version(VERSION).as_deref(), Some("7.1.1"));
        assert_eq!(parse_version("ffmpeg version N-117600-g1234abc Copyright").as_deref(), Some("N-117600-g1234abc"));
        assert_eq!(parse_version("not ffmpeg\n"), None);
        let names = parse_encoders(ENCODERS);
        assert_eq!(names.iter().map(String::as_str).collect::<Vec<_>>(), ["aac", "libopus", "libvpx-vp9"], "the legend isn't listed");
        assert!(parse_encoders("").is_empty());
    }

    #[test]
    fn report_says_which_encoders_are_there() {
        let r = report(&path(), Origin::Path, VERSION, ENCODERS).expect("report");
        assert_eq!((r.version.as_str(), r.video, r.audio, r.usable()), ("7.1.1", true, Some("libopus"), true));
        assert!(r.missing().is_empty());

        // ffmpeg's own opus encoder is accepted when libopus is absent.
        let native = ENCODERS.replace("libopus", "opus");
        assert_eq!(report(&path(), Origin::Path, VERSION, &native).expect("report").audio, Some("opus"));

        let none = " ------\n A....D aac AAC\n";
        let r = report(&path(), Origin::Path, VERSION, none).expect("report");
        assert!(!r.usable());
        assert_eq!(r.missing(), ["libvpx-vp9", "libopus or opus"]);
        assert!(report(&path(), Origin::Path, "hello\n", ENCODERS).is_err());
    }

    #[test]
    fn a_step_that_needs_ffmpeg_gets_what_to_install_and_that_the_recording_is_fine() {
        let missing = status_with(None, |_, _| unreachable!("nothing to probe"));
        let e = missing.require().expect_err("missing");
        assert!(e.contains("isn't installed") && e.contains("SIMEE_FFMPEG") && e.contains("kept as H.264"), "{e}");

        let broken =
            status_with(Some((PathBuf::from("/opt/ff"), Origin::Env)), |p, _| Err(format!("can't run {}: not found", p.display())));
        assert!(matches!(&broken, Status::Missing { why } if why.contains("/opt/ff") && why.contains("SIMEE_FFMPEG")), "{broken:?}");

        let lacking = status_with(Some((path(), Origin::Path)), |p, o| report(p, o, VERSION, " ------\n V....D libvpx-vp9 VP9\n"));
        let e = lacking.require().expect_err("no audio");
        assert!(e.contains("7.1.1") && e.contains("libopus or opus") && !e.contains("libvpx-vp9 encoder"), "{e}");

        let ok = status_with(Some((path(), Origin::Path)), |p, o| report(p, o, VERSION, ENCODERS));
        assert_eq!(ok.require().expect("usable").version, "7.1.1");
    }

    #[test]
    fn install_hints_are_per_host() {
        assert!(install_hint_for("macos").contains("brew install ffmpeg"));
        assert!(install_hint_for("windows").contains("winget"));
        assert!(install_hint_for("linux").contains("apt install ffmpeg"));
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;

        fn fake(dir: &Path, version: &str, encoders: &str, exit: i32) -> PathBuf {
            std::fs::create_dir_all(dir).expect("dir");
            let bin = dir.join("ffmpeg");
            let script = format!(
                "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in\n-version) cat <<'EOF'\n{version}EOF\nexit {exit};;\n-encoders) cat <<'EOF'\n{encoders}EOF\nexit {exit};;\nesac; done\nexit 9\n"
            );
            std::fs::write(&bin, script).expect("write");
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            bin
        }

        #[test]
        fn probe_runs_a_fake_ffmpeg_and_reads_its_answers() {
            let dir = std::env::temp_dir().join(format!("simee-ffmpeg-probe-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let good = fake(&dir.join("good"), VERSION, ENCODERS, 0);
            let r = probe(&good, Origin::Env).expect("probe");
            assert_eq!((r.version.as_str(), r.usable(), r.origin), ("7.1.1", true, Origin::Env));

            let bad = fake(&dir.join("bad"), VERSION, ENCODERS, 1);
            assert!(probe(&bad, Origin::Env).expect_err("exit 1").contains("exited with"));
            assert!(probe(&dir.join("absent"), Origin::Path).expect_err("absent").contains("can't run"));
            let not = fake(&dir.join("not"), "hello\n", ENCODERS, 0);
            assert!(probe(&not, Origin::Path).expect_err("not ffmpeg").contains("isn't used"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
