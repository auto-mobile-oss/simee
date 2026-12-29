//! Driverless microphone input on iOS (#2948): what an app hears instead of the host's input device.
//!
//! simee's in-app shim (`sim-api`'s `native/app_shim.c`, inserted by `launch`) wraps the IOProcs an
//! app's audio stack registers with the simulator's Core Audio HAL, and hands them samples from a
//! source in place of the device's input: a tone, a WAV file or silence. The source and how it
//! plays are [`sim_core::mic`]'s, shared with Android; this module is the rest of the host's half,
//! pure logic: the text file the shim reads, a WAV brought to the shim's sample format, and which
//! files a launch points the shim at.
//!
//! The files live in the device's data directory, `<data>/simee/mic/` ([`dir`]):
//! `device.mic` for every app simee launches on the device, `app-<bundle id>.mic` for one app (it
//! wins over the device's), and a file source's samples beside them as
//! `<stem>-<hash>.f32` (mono float32 little-endian at [`PCM_RATE`]). The shim polls them, so a
//! change reaches an app it is in within about 250 ms.

use std::path::{Path, PathBuf};

pub use sim_core::mic::{Play, Source};

/// The rate a file source's samples are stored at; the shim resamples to the device's rate.
pub const PCM_RATE: u32 = sim_core::mic::RATE;
/// The environment variable that points the shim at [`dir`].
pub const DIR_ENV: &str = "SIMEE_APP_SHIM_MIC_DIR";
/// The environment variable that names the app the shim is in (its `app-<bundle id>.mic`).
pub const BUNDLE_ENV: &str = "SIMEE_APP_SHIM_BUNDLE";
/// The first line of a source file: the format's version, which the shim checks.
const HEADER: &str = "simee-mic 1";
/// Whose microphone a source is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope<'a> {
    /// Every app simee launches on the device that has no source of its own.
    Device,
    /// One app, by bundle id.
    App(&'a str),
}

impl Scope<'_> {
    /// The scope's file name without its extension: `device`, or `app-<bundle id>`. A bundle id is
    /// letters, digits, `.`, `-` and `_` (Apple's own rule, so no path can come out of one).
    pub fn stem(&self) -> Result<String, String> {
        match self {
            Self::Device => Ok("device".into()),
            Self::App(id) => {
                let ok = !id.is_empty()
                    && id.len() <= 255
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                    && !id.starts_with('.');
                if ok { Ok(format!("app-{id}")) } else { Err(format!("`{id}` isn't a bundle id")) }
            }
        }
    }
}

/// The directory a device's sources live in.
pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join("simee").join("mic")
}

/// The source file's text for `source` (never [`Source::Off`], which has no file) played as
/// `play`; `pcm` is a file source's converted samples (`pcm()`). A file source's own path comes
/// last, for [`current`]: the shim ignores it.
pub fn config(source: &Source, play: Play, pcm: Option<&Path>) -> String {
    let mut out = format!("{HEADER}\nsource {}\n", source.kind());
    match source {
        Source::Off | Source::Silence => {}
        Source::Tone { hz, gain } => out.push_str(&format!("hz {hz}\ngain {gain}\n")),
        Source::File { gain, .. } => out.push_str(&format!("gain {gain}\nrate {PCM_RATE}\n")),
    }
    // Left out at their defaults, which a shim from before they existed plays anyway.
    if !play.looped {
        out.push_str("loop 0\n");
    }
    if play.delay_ms > 0 {
        out.push_str(&format!("delay_ms {}\n", play.delay_ms));
    }
    if let Some(d) = play.duration_ms {
        out.push_str(&format!("duration_ms {d}\n"));
    }
    if let (Source::File { path, .. }, Some(pcm)) = (source, pcm) {
        out.push_str(&format!("pcm {}\nfrom {}\n", pcm.display(), path.display()));
    }
    out
}

/// The source `scope` has in `dir` and how it plays ([`Source::Off`] when it has none), read back
/// from what [`set`] wrote.
pub fn current(dir: &Path, scope: Scope<'_>) -> Result<(Source, Play), String> {
    let path = dir.join(format!("{}.mic", scope.stem()?));
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Source::Off, Play::default())),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let value = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' '));
    let number = |key: &str| value(key).and_then(|v| v.parse::<f64>().ok());
    let whole = |key: &str| value(key).and_then(|v| v.parse::<u64>().ok());
    let bad = |e: String| format!("{}: {e}", path.display());
    let source = Source::parse(value("source").unwrap_or(""), number("hz"), number("gain"), value("from")).map_err(bad)?;
    let play = Play::parse(whole("loop").map(|n| n != 0), whole("delay_ms"), whole("duration_ms")).map_err(bad)?;
    Ok((source, play))
}

/// Samples as the shim maps them: float32 little-endian.
fn pcm(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// Writes `bytes` to `path` through a file beside it and a rename, so the shim never reads half.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("writing {}: {e}", path.display())
    })
}

/// Removes `<stem>-*.f32` in `dir` other than `keep`: samples no source names any more. The shim
/// keeps a removed file's samples mapped until it moves on.
fn prune(dir: &Path, stem: &str, keep: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let prefix = format!("{stem}-");
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".f32") && Some(path.as_path()) != keep {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Sets `scope`'s source in `dir` ([`dir`]): writes its file (a file source's samples first), or
/// for [`Source::Off`] removes it. The shim in a running app picks the change up by itself.
pub fn set(dir: &Path, scope: Scope<'_>, source: &Source, play: Play) -> Result<(), String> {
    let stem = scope.stem()?;
    let conf = dir.join(format!("{stem}.mic"));
    if *source == Source::Off {
        match std::fs::remove_file(&conf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("removing {}: {e}", conf.display())),
        }
        prune(dir, &stem, None);
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let samples = match source {
        Source::File { path, .. } => {
            let bytes = pcm(&sim_core::mic::read_file(path)?);
            let out = dir.join(format!("{stem}-{:016x}.f32", fnv1a(&bytes)));
            if !out.is_file() {
                write_atomic(&out, &bytes)?;
            }
            Some(out)
        }
        _ => None,
    };
    write_atomic(&conf, config(source, play, samples.as_deref()).as_bytes())?;
    prune(dir, &stem, samples.as_deref());
    Ok(())
}

/// The environment a launch of `bundle` adds so the shim gives it its source, when it has one (its
/// own, or the device's); `None` when neither is set, so the app launches without the shim.
pub fn launch_env(dir: &Path, bundle: &str) -> Option<Vec<(String, String)>> {
    let app = Scope::App(bundle).stem().ok().map(|s| dir.join(format!("{s}.mic")));
    let applies = dir.join("device.mic").is_file() || app.is_some_and(|a| a.is_file());
    applies.then(|| shim_env(&dir.display().to_string(), bundle))
}

/// The shim's two variables for the source directory `dir` and the app `bundle`: what a launch adds
/// ([`launch_env`]) and a relaunch carries over from the running app.
pub fn shim_env(dir: &str, bundle: &str) -> Vec<(String, String)> {
    vec![(DIR_ENV.into(), dir.into()), (BUNDLE_ENV.into(), bundle.into())]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> sim_core::scratch::Scratch {
        let dir = sim_core::scratch::Scratch::new(name);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn a_scope_names_its_file_and_refuses_what_isnt_a_bundle_id() {
        assert_eq!(Scope::Device.stem().as_deref(), Ok("device"));
        assert_eq!(Scope::App("dev.simee.research.mic").stem().as_deref(), Ok("app-dev.simee.research.mic"));
        for bad in ["", "../x", "a/b", ".hidden", "a b", "a:b"] {
            assert!(Scope::App(bad).stem().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_config_is_the_text_the_shim_reads() {
        let text = |source: &Source, play, pcm: Option<&str>| config(source, play, pcm.map(Path::new));
        assert_eq!(text(&Source::Silence, Play::default(), None), "simee-mic 1\nsource silence\n");
        let tone = Source::Tone { hz: 440.0, gain: 0.5 };
        assert_eq!(text(&tone, Play::default(), None), "simee-mic 1\nsource tone\nhz 440\ngain 0.5\n");
        let file = Source::File { path: "/x.wav".into(), gain: 1.0 };
        let once = Play { looped: false, delay_ms: 250, duration_ms: Some(900) };
        assert_eq!(
            text(&file, once, Some("/d/device-1.f32")),
            "simee-mic 1\nsource file\ngain 1\nrate 48000\nloop 0\ndelay_ms 250\nduration_ms 900\npcm /d/device-1.f32\nfrom /x.wav\n"
        );
    }

    #[test]
    fn set_writes_the_source_and_off_takes_it_away() {
        let dir = scratch("simee-mic-set");
        let mic = dir.join("mic");
        set(&mic, Scope::Device, &Source::Tone { hz: 440.0, gain: 0.5 }, Play::default()).expect("tone");
        assert_eq!(std::fs::read_to_string(mic.join("device.mic")).expect("read"), "simee-mic 1\nsource tone\nhz 440\ngain 0.5\n");

        let wav = dir.join("tone.wav");
        std::fs::write(&wav, sim_core::wav::encode_s16(48_000, 1, &sim_core::wav::tone_s16(330.0, 48_000, 1, 0.5, 0.5))).expect("wav");
        let app = Scope::App("dev.simee.research.mic");
        set(&mic, app, &Source::File { path: wav.clone(), gain: 1.0 }, Play::default()).expect("file");
        let text = std::fs::read_to_string(mic.join("app-dev.simee.research.mic.mic")).expect("read");
        let pcm_path = text.lines().find_map(|l| l.strip_prefix("pcm ")).map(PathBuf::from).expect("pcm line");
        assert_eq!(std::fs::metadata(&pcm_path).expect("pcm").len(), 24_000 * 4);
        assert_eq!(current(&mic, app), Ok((Source::File { path: wav.clone(), gain: 1.0 }, Play::default())));
        assert_eq!(current(&mic, Scope::App("com.example.none")), Ok((Source::Off, Play::default())));
        // Silence for the app: its samples go, the device's tone stays.
        set(&mic, app, &Source::Silence, Play::default()).expect("silence");
        assert!(!pcm_path.exists());
        assert!(mic.join("device.mic").is_file());
        assert_eq!(current(&mic, app), Ok((Source::Silence, Play::default())));
        set(&mic, app, &Source::Off, Play::default()).expect("off");
        assert!(!mic.join("app-dev.simee.research.mic.mic").exists());
        // Off twice is still off.
        set(&mic, app, &Source::Off, Play::default()).expect("off again");
        // A missing WAV is an error that names it, and writes nothing.
        let e = set(&mic, Scope::Device, &Source::File { path: dir.join("none.wav"), gain: 1.0 }, Play::default()).expect_err("refused");
        assert!(e.contains("none.wav"), "{e}");
        assert!(std::fs::read_to_string(mic.join("device.mic")).expect("read").contains("source tone"));
    }

    #[test]
    fn a_launch_carries_the_shims_environment_only_when_a_source_applies() {
        let dir = scratch("simee-mic-launch");
        let mic = dir.join("mic");
        assert_eq!(launch_env(&mic, "com.example.a"), None);
        set(&mic, Scope::App("com.example.a"), &Source::Silence, Play::default()).expect("set");
        let env = launch_env(&mic, "com.example.a").expect("applies");
        assert!(env.contains(&(DIR_ENV.to_owned(), mic.display().to_string())));
        assert!(env.contains(&(BUNDLE_ENV.to_owned(), "com.example.a".to_owned())));
        assert_eq!(env, shim_env(&mic.display().to_string(), "com.example.a"));
        assert_eq!(launch_env(&mic, "com.example.b"), None);
        set(&mic, Scope::Device, &Source::Silence, Play::default()).expect("set");
        assert!(launch_env(&mic, "com.example.b").is_some());
    }
}
