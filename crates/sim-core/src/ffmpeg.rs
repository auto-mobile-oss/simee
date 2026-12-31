//! The host's `ffmpeg`, which the recorder and player run as a subprocess (#1031, #1047).
//!
//! simee doesn't ship or download one: it uses the user's own install (their license choice).
//! [`locate`] finds it, an explicit `SIMEE_FFMPEG` path first, else `PATH` by [`crate::exe`]'s rules
//! (so `ffmpeg.exe` on Windows) and then the folders package managers install it in, since a process that cron or
//! launchd starts has a short `PATH`; [`probe`] runs it, bounded by [`PROBE_TIMEOUT`], for its version,
//! encoders and the options the transcode sets (an older ffmpeg can have the encoders but not an
//! option, #1617), and [`status`] caches what it learned per path until the file changes. A recording works without ffmpeg (its segments stay
//! H.264, `transcode_off`); only the transcode and save steps need it, and [`Status::require`] is
//! the error they give when it is missing or lacks an encoder or option, with [`install_hint_for`] for the host.
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// The variable that names the `ffmpeg` to use, ahead of `PATH`.
pub const ENV: &str = "SIMEE_FFMPEG";
/// The video encoder the transcode needs.
pub const VIDEO_ENCODER: &str = "libvpx-vp9";
/// The audio encoders the transcode accepts, best first: `libopus`, else ffmpeg's own `opus`.
pub const AUDIO_ENCODERS: [&str; 2] = ["libopus", "opus"];
/// The option that keeps each frame's own time, best first: `-fps_mode` (ffmpeg 5.1 and later), else
/// `-vsync`, which it replaced (ffmpeg 4.4 answers `-fps_mode` with "Option not found", #1617).
pub const SYNC_OPTIONS: [&str; 2] = ["-fps_mode", "-vsync"];
/// The class `-h full` lists [`VIDEO_ENCODER`]'s options under (`<class> AVOptions:`; the class
/// name is each encoder's own, not always `<name> encoder`), and the ones the transcode sets.
pub const VIDEO_CLASS: &str = "libvpx-vp9 encoder";
pub const VIDEO_OPTIONS: [&str; 6] = ["-crf", "-deadline", "-cpu-used", "-row-mt", "-tune-content", "-auto-alt-ref"];
/// The class `libopus`'s options are listed under (no ` encoder`; its decoder's is `libopusdec`), and
/// the ones the transcode sets.
pub const LIBOPUS_CLASS: &str = "libopus";
pub const LIBOPUS_OPTIONS: [&str; 2] = ["-vbr", "-application"];

/// How long one probe command may run: a hung ffmpeg must not hang the caller (the API's
/// `tooling_inventory`, a transcode's preflight).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a binary came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The path `SIMEE_FFMPEG` names.
    Env,
    /// Found on `PATH` or in one of [`usual_dirs`].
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
    locate_with(std::env::var_os(ENV), || {
        crate::exe::find("ffmpeg").or_else(|| find_in(&usual_dirs(std::env::consts::OS, |k| std::env::var_os(k))))
    })
}

/// The folders package managers put `ffmpeg` in on `os` (a `std::env::consts::OS` value), looked in after `PATH`.
pub fn usual_dirs(os: &str, var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let under =
        |k: &str, rest: &[&str]| var(k).filter(|v| !v.is_empty()).map(|v| rest.iter().fold(PathBuf::from(v), |dir, part| dir.join(part)));
    match os {
        // Homebrew's two and MacPorts'.
        "macos" => ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from).into(),
        "windows" => [
            under("LOCALAPPDATA", &["Microsoft", "WinGet", "Links"]),
            under("ProgramData", &["chocolatey", "bin"]),
            under("USERPROFILE", &["scoop", "shims"]),
        ]
        .into_iter()
        .flatten()
        .collect(),
        _ => ["/usr/local/bin", "/usr/bin", "/snap/bin", "/home/linuxbrew/.linuxbrew/bin"].map(PathBuf::from).into(),
    }
}

/// The `ffmpeg` in the first of `dirs` that has one.
fn find_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|d| crate::exe::in_dir(d, "ffmpeg", crate::exe::Os::HOST)).find(|p| p.is_file())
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
    /// The first of [`SYNC_OPTIONS`] it knows: what the transcode passes to keep frame times.
    pub sync: Option<&'static str>,
    /// The encoder options the transcode sets that `-h full` doesn't list for the encoder found
    /// (`libvpx-vp9 -tune-content`).
    pub unknown_options: Vec<String>,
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

    /// ffmpeg's own `opus` encoder is the one it keeps experimental: it only encodes with
    /// `-strict experimental`, and libopus is the better one.
    pub fn experimental_audio(&self) -> bool {
        self.audio == Some("opus")
    }

    /// The audio arguments for the transcode with the encoder found: `-c:a libopus`, or for ffmpeg's
    /// own encoder `-c:a opus -strict experimental`. Empty when there is no Opus encoder.
    pub fn audio_args(&self) -> Vec<&'static str> {
        match self.audio {
            Some("opus") => vec!["-c:a", "opus", "-strict", "experimental"],
            Some(name) => vec!["-c:a", name],
            None => Vec::new(),
        }
    }

    /// The options the transcode sets that this build doesn't know, as written for a person.
    pub fn missing_options(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.sync.is_none() {
            out.push(SYNC_OPTIONS.join(" or "));
        }
        out.extend(self.unknown_options.iter().cloned());
        out
    }

    /// Whether it can do the transcode: the encoders, and every option the transcode sets.
    pub fn usable(&self) -> bool {
        self.video && self.audio.is_some() && self.missing_options().is_empty()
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

/// The options `ffmpeg -hide_banner -h full` lists: ffmpeg's own (each line `-name ...` or, from
/// 7.0, `-name[:<stream_spec>] ...`, before the first `... AVOptions:` header), and each
/// `<class> AVOptions:` section's indented `-name <type> ...` rows, by class name.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub global: BTreeSet<String>,
    pub classes: std::collections::BTreeMap<String, BTreeSet<String>>,
}

/// Reads `-h full`'s answer into [`Options`].
pub fn parse_options(output: &str) -> Options {
    let mut out = Options::default();
    // `None` before the first AVOptions header, then the class whose section this is.
    let mut section: Option<String> = None;
    for line in output.lines() {
        if let Some(header) = line.strip_suffix(" AVOptions:").filter(|_| !line.starts_with(' ')) {
            section = Some(header.to_owned());
            continue;
        }
        let Some(rest) = line.trim_start().strip_prefix('-') else { continue };
        let name: String = rest.chars().take_while(|c| !c.is_whitespace() && *c != '[').collect();
        if name.is_empty() {
            continue;
        }
        let set = match &section {
            None => &mut out.global,
            Some(class) => out.classes.entry(class.clone()).or_default(),
        };
        set.insert(format!("-{name}"));
    }
    out
}

/// A [`Report`] from the three outputs, or why they aren't ffmpeg's.
pub fn report(path: &Path, origin: Origin, version_output: &str, encoders_output: &str, help_output: &str) -> Result<Report, String> {
    let version = parse_version(version_output)
        .ok_or_else(|| format!("{} didn't answer `-version` as ffmpeg does, so it isn't used", path.display()))?;
    let encoders = parse_encoders(encoders_output);
    let audio = AUDIO_ENCODERS.into_iter().find(|e| encoders.contains(*e));
    let video = encoders.contains(VIDEO_ENCODER);
    let options = parse_options(help_output);
    let sync = SYNC_OPTIONS.into_iter().find(|o| options.global.contains(*o));
    let mut unknown_options = Vec::new();
    let mut need = |encoder: &str, class: &str, wanted: &[&str]| {
        let known = options.classes.get(class);
        let unknown = wanted.iter().filter(|o| !known.is_some_and(|k| k.contains(**o)));
        unknown_options.extend(unknown.map(|o| format!("{encoder} {o}")));
    };
    if video {
        need(VIDEO_ENCODER, VIDEO_CLASS, &VIDEO_OPTIONS);
    }
    if audio == Some("libopus") {
        need("libopus", LIBOPUS_CLASS, &LIBOPUS_OPTIONS);
    }
    Ok(Report { path: path.to_path_buf(), origin, version, video, audio, sync, unknown_options })
}

/// Runs `path -version`, `path -hide_banner -encoders` and `path -hide_banner -h full`, each for at
/// most [`PROBE_TIMEOUT`].
pub fn probe(path: &Path, origin: Origin) -> Result<Report, String> {
    probe_within(path, origin, PROBE_TIMEOUT)
}

/// [`probe`] with each command bounded by `limit`: one that outruns it is killed and reported.
pub fn probe_within(path: &Path, origin: Origin, limit: Duration) -> Result<Report, String> {
    let run = |args: &[&str]| -> Result<String, String> {
        let mut child = Command::new(path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("can't run {}: {e}", path.display()))?;
        // Drained on its own thread, so output larger than the pipe can't stall the child.
        let mut stdout = child.stdout.take().ok_or_else(|| format!("can't read {}'s output", path.display()))?;
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = stdout.read_to_end(&mut out);
            out
        });
        let deadline = Instant::now() + limit;
        let pace = crate::child_wait::Pace::new(Duration::from_millis(10));
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => pace.rest(),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "`{} {}` didn't answer within {}s, so it isn't used",
                        path.display(),
                        args.join(" "),
                        limit.as_secs_f32()
                    ));
                }
                Err(e) => return Err(format!("can't wait for {}: {e}", path.display())),
            }
        };
        let out = reader.join().unwrap_or_default();
        if !status.success() {
            return Err(format!("`{} {}` exited with {status}", path.display(), args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    };
    let version = run(&["-hide_banner", "-version"])?;
    let encoders = run(&["-hide_banner", "-encoders"])?;
    let help = run(&["-hide_banner", "-h", "full"])?;
    report(path, origin, &version, &encoders, &help)
}

/// What the host has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Probed: it runs. It may still lack an encoder ([`Report::missing`]).
    Found(Report),
    /// No ffmpeg: none found, or no file where `SIMEE_FFMPEG` says (`why`).
    Missing { why: String },
    /// There is one, and it couldn't be run, didn't answer in time or answered nonsense (`why`): a busy host or an
    /// upgrade in progress. What it can do isn't known, and may be soon.
    Unanswered { why: String },
}

impl Status {
    /// The working report, or the error a step that needs ffmpeg gives: what is missing and how
    /// to install it, and that the recording itself is unaffected.
    pub fn require(&self) -> Result<&Report, String> {
        match self {
            Status::Found(r) if r.usable() => Ok(r),
            Status::Found(r) if r.missing().is_empty() => Err(format!(
                "ffmpeg {} at {} doesn't know the {} option{} the transcode sets, so it is too old; {}. The recording is kept as H.264 meanwhile",
                r.version,
                r.path.display(),
                r.missing_options().join(" and the "),
                if r.missing_options().len() > 1 { "s" } else { "" },
                install_hint_for(std::env::consts::OS),
            )),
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
            Status::Unanswered { why } => Err(format!("{why}. The recording is kept as H.264 meanwhile")),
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

/// What the file was when it was probed: a changed one (an in-place upgrade) is probed again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub modified: SystemTime,
    pub len: u64,
}

impl Stamp {
    /// The file's stamp; `None` when it can't be read (a bare name only the OS resolves), which
    /// is never cached.
    pub fn of(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(Stamp { modified: m.modified().ok()?, len: m.len() })
    }
}

/// A probed binary kept by path, origin and [`Stamp`].
#[derive(Default)]
pub struct Cache(Vec<(Stamp, Report)>);

impl Cache {
    /// The cached report for `path` when its `stamp` is the one probed, else `probe`'s, which
    /// replaces any older entry for the path. Without a stamp it always probes.
    pub fn get(
        &mut self,
        path: &Path,
        origin: Origin,
        stamp: Option<Stamp>,
        probe: impl FnOnce(&Path, Origin) -> Result<Report, String>,
    ) -> Result<Report, String> {
        let Some(stamp) = stamp else { return probe(path, origin) };
        if let Some((_, r)) = self.0.iter().find(|(s, r)| *s == stamp && r.path == path && r.origin == origin) {
            return Ok(r.clone());
        }
        let r = probe(path, origin)?;
        self.0.retain(|(_, old)| !(old.path == path && old.origin == origin));
        self.0.push((stamp, r.clone()));
        Ok(r)
    }
}

/// [`status_with`] on this process's environment, probing a path once and keeping what it said
/// until the file's modification time or size changes. A missing ffmpeg isn't cached: installing
/// one takes effect on the next call.
pub fn status() -> Status {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    status_with(locate(), |path, origin| {
        let stamp = Stamp::of(path);
        cache.lock().unwrap_or_else(|e| e.into_inner()).get(path, origin, stamp, probe)
    })
}

/// The status for a located binary, `probe` doing the work.
pub fn status_with(located: Option<(PathBuf, Origin)>, probe: impl FnOnce(&Path, Origin) -> Result<Report, String>) -> Status {
    match located {
        None => {
            Status::Missing { why: format!("ffmpeg isn't installed (none on PATH or in the usual install folders, and {ENV} isn't set)") }
        }
        Some((path, origin)) => match probe(&path, origin) {
            Ok(r) => Status::Found(r),
            Err(why) => {
                let why = if origin == Origin::Env { format!("{why} ({ENV})") } else { why };
                if is_there(&path) { Status::Unanswered { why } } else { Status::Missing { why } }
            }
        },
    }
}

/// Whether the program at `path` exists; a bare name is one on `PATH`. Unless that is certain, it does.
fn is_there(path: &Path) -> bool {
    if path.parent().is_some_and(|dir| dir.as_os_str().is_empty()) {
        return path.to_str().is_none_or(|name| crate::exe::find(name).is_some());
    }
    path.try_exists().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERSION: &str = "ffmpeg version 7.1.1 Copyright (c) 2000-2025 the FFmpeg developers\nbuilt with clang\n";
    const ENCODERS: &str = "Encoders:\n V..... = Video\n A..... = Audio\n ------\n V....D libvpx-vp9           libvpx VP9 (codec vp9)\n A....D libopus              libopus Opus (codec opus)\n A....D aac                  AAC\n";

    /// `-h full` as ffmpeg 7.0 answers it, cut to the lines the probe reads (the section titles are
    /// each encoder's class: `libvpx-vp9 encoder`, but `libopus`).
    const HELP: &str = "Hyper fast Audio and Video encoder\n\nGetting help:\n    -h      -- print basic options\n\nPer-file main options:\n-vsync <>           set video sync method globally; deprecated, use -fps_mode\n-fps_mode[:<stream_spec>]  set framerate mode for matching video streams; overrides vsync\n\nAVCodecContext AVOptions:\n  -b                 <int64>      E..VA...... set bitrate (in bits/s) (from 0 to INT_MAX) (default 200000)\n\nlibopus AVOptions:\n  -application       <int>        E...A...... Intended application type (from 2048 to 2051) (default audio)\n     voip            2048         E...A...... Favor improved speech intelligibility\n  -vbr               <int>        E...A...... Variable bit rate mode (from 0 to 2) (default on)\n\nlibvpx-vp9 encoder AVOptions:\n  -deadline          <int>        E..V....... Time to spend encoding, in microseconds. (from INT_MIN to INT_MAX) (default good)\n     good            1000000      E..V.......\n  -crf               <int>        E..V....... Select the quality for constant quality mode (from -1 to 63) (default -1)\n  -auto-alt-ref      <int>        E..V....... Enable use of alternate reference frames (2-pass only) (from -1 to 6) (default -1)\n  -cpu-used          <int>        E..V....... Quality/Speed ratio modifier (from -8 to 8) (default 1)\n  -row-mt            <boolean>    E..V....... Row based multi-threading (default auto)\n  -tune-content      <int>        E..V....... Tune content type (from -1 to 2) (default -1)\n";

    /// ffmpeg 4.4 (Ubuntu 22.04's): `-vsync`, no `-fps_mode`, and options without a stream spec.
    fn help_4_4() -> String {
        HELP.replace(
            "-vsync <>           set video sync method globally; deprecated, use -fps_mode\n",
            "-vsync              video sync method\n",
        )
        .replace("-fps_mode[:<stream_spec>]  set framerate mode for matching video streams; overrides vsync\n", "")
    }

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
        let r = report(&path(), Origin::Path, VERSION, ENCODERS, HELP).expect("report");
        assert_eq!((r.version.as_str(), r.video, r.audio, r.usable()), ("7.1.1", true, Some("libopus"), true));
        assert!(r.missing().is_empty());

        // ffmpeg's own opus encoder is accepted when libopus is absent.
        let native = ENCODERS.replace("libopus", "opus");
        let r = report(&path(), Origin::Path, VERSION, &native, HELP).expect("report");
        assert_eq!(r.audio, Some("opus"));
        // ...but only with -strict experimental (#1141).
        assert!(r.experimental_audio());
        assert_eq!(r.audio_args(), ["-c:a", "opus", "-strict", "experimental"]);
        let good = report(&path(), Origin::Path, VERSION, ENCODERS, HELP).expect("report");
        assert!(!good.experimental_audio());
        assert_eq!(good.audio_args(), ["-c:a", "libopus"]);

        let none = " ------\n A....D aac AAC\n";
        let r = report(&path(), Origin::Path, VERSION, none, HELP).expect("report");
        assert!(!r.usable());
        assert_eq!(r.missing(), ["libvpx-vp9", "libopus or opus"]);
        assert!(report(&path(), Origin::Path, "hello\n", ENCODERS, HELP).is_err());
    }

    #[test]
    fn help_lists_ffmpegs_own_options_and_each_encoders() {
        let o = parse_options(HELP);
        assert_eq!(
            o.global.iter().map(String::as_str).collect::<Vec<_>>(),
            ["-fps_mode", "-h", "-vsync"],
            "the stream spec isn't the name"
        );
        let vp9 = &o.classes["libvpx-vp9 encoder"];
        assert!(vp9.contains("-tune-content") && !vp9.contains("-vbr"));
        assert_eq!(o.classes["libopus"].len(), 2, "an enum's values aren't options: {:?}", o.classes["libopus"]);
        assert!(o.classes["AVCodecContext"].contains("-b") && !o.global.contains("-b"));
        assert_eq!(parse_options(""), Options::default());
    }

    /// #1617: ffmpeg 4.4 has the encoders but not `-fps_mode`; it gets `-vsync`, which it knows.
    #[test]
    fn the_frame_time_option_is_the_one_this_ffmpeg_knows() {
        let r = report(&path(), Origin::Path, VERSION, ENCODERS, HELP).expect("report");
        assert_eq!((r.sync, r.usable()), (Some("-fps_mode"), true));
        let old = report(&path(), Origin::Path, "ffmpeg version 4.4.2-0ubuntu0.22.04.1 Copyright", ENCODERS, &help_4_4()).expect("4.4");
        assert_eq!((r.unknown_options.len(), old.sync, old.usable()), (0, Some("-vsync"), true));
    }

    /// An ffmpeg with the encoders but without an option the transcode sets is refused up front,
    /// with its version and how to install one, not left to fail every transcode.
    #[test]
    fn an_ffmpeg_without_an_option_the_transcode_sets_is_refused_with_its_version() {
        let neither = help_4_4().replace("-vsync              video sync method\n", "");
        let old = "ffmpeg version 3.0 Copyright";
        let r = report(&path(), Origin::Path, old, ENCODERS, &neither).expect("report");
        assert_eq!((r.sync, r.usable()), (None, false));
        assert!(r.missing().is_empty(), "it has the encoders");
        assert_eq!(r.missing_options(), ["-fps_mode or -vsync"]);
        let e = Status::Found(r).require().expect_err("unusable");
        assert!(e.contains("ffmpeg 3.0") && e.contains("-fps_mode or -vsync option ") && e.contains("install ffmpeg"), "{e}");
        assert!(e.contains("kept as H.264"), "{e}");

        let no_tune = HELP.replace("  -tune-content ", "  -tune-other ");
        let r = report(&path(), Origin::Path, VERSION, ENCODERS, &no_tune).expect("report");
        assert_eq!((r.missing_options(), r.usable()), (vec!["libvpx-vp9 -tune-content".to_owned()], false));
        let no_opus_opts =
            report(&path(), Origin::Path, VERSION, ENCODERS, &HELP.replace("libopus AVOptions", "libopusdec AVOptions")).expect("report");
        assert_eq!(no_opus_opts.missing_options(), ["libopus -vbr", "libopus -application"]);
        assert!(Status::Found(no_opus_opts).require().expect_err("unusable").contains("options the transcode sets"));
        // Options are checked for the encoders found: an ffmpeg missing an encoder says that.
        let no_vp9 = report(&path(), Origin::Path, VERSION, " ------\n A....D libopus Opus\n", "").expect("report");
        assert_eq!(no_vp9.unknown_options, ["libopus -vbr", "libopus -application"]);
        assert!(Status::Found(no_vp9).require().expect_err("unusable").contains("lacks the libvpx-vp9 encoder"));
    }

    #[test]
    fn a_step_that_needs_ffmpeg_gets_what_to_install_and_that_the_recording_is_fine() {
        let missing = status_with(None, |_, _| unreachable!("nothing to probe"));
        let e = missing.require().expect_err("missing");
        assert!(e.contains("isn't installed") && e.contains("SIMEE_FFMPEG") && e.contains("kept as H.264"), "{e}");

        let broken =
            status_with(Some((PathBuf::from("/opt/ff"), Origin::Env)), |p, _| Err(format!("can't run {}: not found", p.display())));
        assert!(matches!(&broken, Status::Missing { why } if why.contains("/opt/ff") && why.contains("SIMEE_FFMPEG")), "{broken:?}");

        let lacking = status_with(Some((path(), Origin::Path)), |p, o| report(p, o, VERSION, " ------\n V....D libvpx-vp9 VP9\n", HELP));
        let e = lacking.require().expect_err("no audio");
        assert!(e.contains("7.1.1") && e.contains("libopus or opus") && !e.contains("libvpx-vp9 encoder"), "{e}");

        let ok = status_with(Some((path(), Origin::Path)), |p, o| report(p, o, VERSION, ENCODERS, HELP));
        assert_eq!(ok.require().expect("usable").version, "7.1.1");
    }

    /// #1141: a probed binary is probed again once its file changes, not before.
    #[test]
    fn the_cache_follows_the_file_not_just_the_path() {
        let stamp = |secs: u64, len: u64| Some(Stamp { modified: SystemTime::UNIX_EPOCH + Duration::from_secs(secs), len });
        let mut calls = 0;
        let mut cache = Cache::default();
        let mut get = |cache: &mut Cache, stamp: Option<Stamp>, encoders: &str| {
            cache
                .get(&path(), Origin::Path, stamp, |p, o| {
                    calls += 1;
                    report(p, o, VERSION, encoders, HELP)
                })
                .expect("report")
        };
        assert!(get(&mut cache, stamp(1, 10), " ------\n V....D libvpx-vp9 VP9\n").audio.is_none());
        assert!(get(&mut cache, stamp(1, 10), ENCODERS).audio.is_none(), "unchanged file: the cached answer");
        assert_eq!(get(&mut cache, stamp(2, 10), ENCODERS).audio, Some("libopus"), "upgraded in place: probed again");
        assert_eq!(get(&mut cache, stamp(2, 11), ENCODERS).audio, Some("libopus"));
        get(&mut cache, None, ENCODERS);
        get(&mut cache, None, ENCODERS);
        assert_eq!(calls, 5, "no stamp, no caching");
        assert_eq!(cache.0.len(), 1, "one entry per path");
    }

    /// A process that cron or launchd starts has a short `PATH`: the package managers' folders come after it.
    #[test]
    fn the_usual_install_folders_are_looked_in() {
        let none = |_: &str| None;
        assert!(usual_dirs("macos", none).contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(usual_dirs("linux", none).contains(&PathBuf::from("/usr/local/bin")));
        assert!(usual_dirs("windows", none).is_empty());
        let windows = usual_dirs("windows", |k| (k == "LOCALAPPDATA").then(|| "base".into()));
        assert_eq!(windows, [Path::new("base").join("Microsoft").join("WinGet").join("Links")]);
        let dir = crate::scratch::Scratch::new("simee-ffmpeg-folders");
        let bin = crate::exe::in_dir(dir.path(), "ffmpeg", crate::exe::Os::HOST);
        assert_eq!(find_in(&[dir.join("absent"), dir.to_path_buf()]), None);
        std::fs::write(&bin, b"").expect("a file");
        assert_eq!(find_in(&[dir.join("absent"), dir.to_path_buf()]), Some(bin));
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
        fn fake(dir: &Path, version: &str, encoders: &str, help: &str, exit: i32) -> PathBuf {
            std::fs::create_dir_all(dir).expect("dir");
            let bin = dir.join("ffmpeg");
            let script = format!(
                "for a in \"$@\"; do case \"$a\" in\n-version) cat <<'EOF'\n{version}EOF\nexit {exit};;\n-encoders) cat <<'EOF'\n{encoders}EOF\nexit {exit};;\nfull) cat <<'EOF'\n{help}EOF\nexit {exit};;\nesac; done\nexit 9\n"
            );
            crate::script::write_script(&bin, &script);
            bin
        }

        #[test]
        fn probe_runs_a_fake_ffmpeg_and_reads_its_answers() {
            let dir = std::env::temp_dir().join(format!("simee-ffmpeg-probe-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let good = fake(&dir.join("good"), VERSION, ENCODERS, HELP, 0);
            let r = probe(&good, Origin::Env).expect("probe");
            assert_eq!((r.version.as_str(), r.usable(), r.origin, r.sync), ("7.1.1", true, Origin::Env, Some("-fps_mode")));
            // #1617: the probe asks for the options too, and 4.4's answer is read as 4.4's.
            let old = fake(&dir.join("old"), VERSION, ENCODERS, &help_4_4(), 0);
            assert_eq!(probe(&old, Origin::Env).expect("probe").sync, Some("-vsync"));

            let bad = fake(&dir.join("bad"), VERSION, ENCODERS, HELP, 1);
            assert!(probe(&bad, Origin::Env).expect_err("exit 1").contains("exited with"));
            assert!(probe(&dir.join("absent"), Origin::Path).expect_err("absent").contains("can't run"));
            let not = fake(&dir.join("not"), "hello\n", ENCODERS, HELP, 0);
            assert!(probe(&not, Origin::Path).expect_err("not ffmpeg").contains("isn't used"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// #1141: an ffmpeg that never answers is killed and reported, not waited on.
        #[test]
        fn probe_gives_up_on_a_hung_ffmpeg() {
            let dir = std::env::temp_dir().join(format!("simee-ffmpeg-hung-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            let bin = dir.join("ffmpeg");
            crate::script::write_script(&bin, "exec sleep 30\n");
            let started = Instant::now();
            let e = probe_within(&bin, Origin::Path, Duration::from_millis(200)).expect_err("hung");
            assert!(e.contains("didn't answer within") && started.elapsed() < Duration::from_secs(10), "{e} after {:?}", started.elapsed());
            // There is an ffmpeg, so what it can do isn't known: not the same as none.
            let hung = status_with(Some((bin.clone(), Origin::Path)), |p, o| probe_within(p, o, Duration::from_millis(200)));
            assert!(matches!(&hung, Status::Unanswered { why } if why.contains("didn't answer within")), "{hung:?}");
            assert!(!hung.require().expect_err("hung").contains("install ffmpeg"));
            std::fs::remove_file(&bin).expect("uninstalled");
            assert!(matches!(status_with(Some((bin, Origin::Path)), probe), Status::Missing { .. }), "it is gone");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
