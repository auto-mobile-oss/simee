//! Driverless microphone input on iOS (#2948): what an app hears instead of the host's input device.
//!
//! simee's in-app shim (`sim-api`'s `native/app_shim.c`, inserted by `launch`) wraps the IOProcs an
//! app's audio stack registers with the simulator's Core Audio HAL, and hands them samples from a
//! source in place of the device's input: a tone, a WAV file (looped) or silence. This module is
//! the host's half, pure logic: a source's parameters, the text file the shim reads, a WAV brought
//! to the shim's sample format, and which files a launch points the shim at.
//!
//! The files live in the device's data directory, `<data>/simee/mic/` ([`dir`]):
//! `device.mic` for every app simee launches on the device, `app-<bundle id>.mic` for one app (it
//! wins over the device's), and a file source's samples beside them as
//! `<stem>-<hash>.f32` (mono float32 little-endian at [`PCM_RATE`]). The shim polls them, so a
//! change reaches an app it is in within about 250 ms.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The rate a file source's samples are stored at; the shim resamples to the device's rate.
pub const PCM_RATE: u32 = 48_000;
/// The longest file source, in seconds (48 kHz float: 115 MB).
pub const MAX_SECONDS: u64 = 600;
/// The environment variable that points the shim at [`dir`].
pub const DIR_ENV: &str = "SIMEE_APP_SHIM_MIC_DIR";
/// The environment variable that names the app the shim is in (its `app-<bundle id>.mic`).
pub const BUNDLE_ENV: &str = "SIMEE_APP_SHIM_BUNDLE";
/// The first line of a source file: the format's version, which the shim checks.
const HEADER: &str = "simee-mic 1";
/// A tone's frequency and gain when the call gives none.
const DEFAULT_HZ: f64 = 440.0;
const DEFAULT_TONE_GAIN: f64 = 0.5;

/// What an app's microphone gives.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The host's input device again (the source file is removed).
    Off,
    /// Zeros: a call can start on a host with no sound.
    Silence,
    /// A sine at `hz`, `gain` of full scale.
    Tone { hz: f64, gain: f64 },
    /// A WAV file on the host, looped, at `gain`.
    File { path: PathBuf, gain: f64 },
}

/// Whose microphone a source is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope<'a> {
    /// Every app simee launches on the device that has no source of its own.
    Device,
    /// One app, by bundle id.
    App(&'a str),
}

impl Source {
    /// The source a call names: `kind` is off, silence, tone or file; `hz` and `gain` are a tone's
    /// (440 Hz, 0.5) and `gain` a file's (1.0); `path` is a file's absolute path.
    pub fn parse(kind: &str, hz: Option<f64>, gain: Option<f64>, path: Option<&str>) -> Result<Self, String> {
        let gain_of = |default: f64| -> Result<f64, String> {
            let g = gain.unwrap_or(default);
            if (0.0..=1.0).contains(&g) { Ok(g) } else { Err(format!("gain must be 0 to 1 (of full scale), not {g}")) }
        };
        let only = |what: &str, given: bool| -> Result<(), String> {
            if given { Err(format!("`{what}` doesn't apply to source {kind}")) } else { Ok(()) }
        };
        match kind {
            "off" | "silence" => {
                only("hz", hz.is_some())?;
                only("gain", gain.is_some())?;
                only("path", path.is_some())?;
                Ok(if kind == "off" { Self::Off } else { Self::Silence })
            }
            "tone" => {
                only("path", path.is_some())?;
                let hz = hz.unwrap_or(DEFAULT_HZ);
                // Up to the Nyquist rate of the slowest input a simulator runs (44.1 kHz).
                if !(1.0..=22_050.0).contains(&hz) {
                    return Err(format!("hz must be 1 to 22050, not {hz}"));
                }
                Ok(Self::Tone { hz, gain: gain_of(DEFAULT_TONE_GAIN)? })
            }
            "file" => {
                only("hz", hz.is_some())?;
                let path = path.ok_or("source file needs `path`: a WAV file on the host")?;
                let p = Path::new(path);
                if !p.is_absolute() {
                    return Err(format!("path must be absolute, not `{path}`"));
                }
                Ok(Self::File { path: p.to_path_buf(), gain: gain_of(1.0)? })
            }
            other => Err(format!("source must be off, silence, tone or file, not `{other}`")),
        }
    }

    /// The source's name, as the call gives it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Silence => "silence",
            Self::Tone { .. } => "tone",
            Self::File { .. } => "file",
        }
    }

    /// The source as a reply: `{source, hz, gain, path}`, null where it has none.
    pub fn describe(&self) -> Value {
        let (hz, gain, path) = match self {
            Self::Off | Self::Silence => (None, None, None),
            Self::Tone { hz, gain } => (Some(*hz), Some(*gain), None),
            Self::File { path, gain } => (None, Some(*gain), Some(path.display().to_string())),
        };
        json!({"source": self.kind(), "hz": hz, "gain": gain, "path": path})
    }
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

/// The source file's text for `source` (never [`Source::Off`], which has no file); `pcm` is a file
/// source's converted samples ([`pcm`]).
pub fn config(source: &Source, pcm: Option<&Path>) -> String {
    let mut out = format!("{HEADER}\nsource {}\n", source.kind());
    match source {
        Source::Off | Source::Silence => {}
        Source::Tone { hz, gain } => out.push_str(&format!("hz {hz}\ngain {gain}\n")),
        Source::File { gain, .. } => {
            out.push_str(&format!("gain {gain}\nrate {PCM_RATE}\n"));
            if let Some(pcm) = pcm {
                out.push_str(&format!("pcm {}\n", pcm.display()));
            }
        }
    }
    out
}

/// A WAV file's audio as the shim reads it: mono (the channels averaged), at [`PCM_RATE`], float32
/// little-endian. At most [`MAX_SECONDS`]; an empty file is refused (it would loop nothing).
pub fn pcm(wav: &[u8]) -> Result<Vec<u8>, String> {
    let parsed = sim_core::wav::parse(wav)?;
    let frames = parsed.frames();
    if frames == 0 {
        return Err("the WAV file has no samples".into());
    }
    if frames / u64::from(parsed.rate) > MAX_SECONDS {
        return Err(format!("the WAV file is {} s long; a source is at most {MAX_SECONDS} s", frames / u64::from(parsed.rate)));
    }
    Ok(parsed.mono_at(PCM_RATE).iter().flat_map(|s| s.to_le_bytes()).collect())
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
pub fn set(dir: &Path, scope: Scope<'_>, source: &Source) -> Result<(), String> {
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
            let wav = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
            let bytes = pcm(&wav).map_err(|e| format!("{}: {e}", path.display()))?;
            let out = dir.join(format!("{stem}-{:016x}.f32", fnv1a(&bytes)));
            if !out.is_file() {
                write_atomic(&out, &bytes)?;
            }
            Some(out)
        }
        _ => None,
    };
    write_atomic(&conf, config(source, samples.as_deref()).as_bytes())?;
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
    fn a_source_is_parsed_with_its_defaults_and_ranges() {
        assert_eq!(Source::parse("tone", None, None, None), Ok(Source::Tone { hz: 440.0, gain: 0.5 }));
        assert_eq!(Source::parse("tone", Some(660.0), Some(0.25), None), Ok(Source::Tone { hz: 660.0, gain: 0.25 }));
        assert_eq!(Source::parse("silence", None, None, None), Ok(Source::Silence));
        assert_eq!(Source::parse("off", None, None, None), Ok(Source::Off));
        // A platform-absolute path: `/tmp/a.wav` has no drive prefix, so it isn't absolute on Windows.
        let wav = std::env::temp_dir().join("a.wav");
        assert_eq!(Source::parse("file", None, None, wav.to_str()), Ok(Source::File { path: wav.clone(), gain: 1.0 }));
        assert!(Source::parse("tone", Some(0.0), None, None).expect_err("refused").contains("hz must be"));
        assert!(Source::parse("tone", Some(30_000.0), None, None).expect_err("refused").contains("hz must be"));
        assert!(Source::parse("tone", None, Some(1.5), None).expect_err("refused").contains("gain must be"));
        assert!(Source::parse("file", None, None, None).expect_err("refused").contains("needs `path`"));
        assert!(Source::parse("file", None, None, Some("a.wav")).expect_err("refused").contains("absolute"));
        assert!(Source::parse("silence", Some(440.0), None, None).expect_err("refused").contains("`hz` doesn't apply"));
        assert!(Source::parse("noise", None, None, None).expect_err("refused").contains("off, silence, tone or file"));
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
        assert_eq!(config(&Source::Silence, None), "simee-mic 1\nsource silence\n");
        assert_eq!(config(&Source::Tone { hz: 440.0, gain: 0.5 }, None), "simee-mic 1\nsource tone\nhz 440\ngain 0.5\n");
        let file = Source::File { path: "/x.wav".into(), gain: 1.0 };
        assert_eq!(
            config(&file, Some(Path::new("/d/device-1.f32"))),
            "simee-mic 1\nsource file\ngain 1\nrate 48000\npcm /d/device-1.f32\n"
        );
    }

    #[test]
    fn a_wav_becomes_mono_float_at_48k_with_its_tone_kept() {
        // One second of stereo 660 Hz at 44.1 kHz.
        let wav = sim_core::wav::encode_s16(44_100, 2, &sim_core::wav::tone_s16(660.0, 44_100, 2, 1.0, 0.5));
        let bytes = pcm(&wav).expect("pcm");
        let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        assert!((samples.len() as i64 - 48_000).abs() <= 2, "{} frames", samples.len());
        let hz = sim_core::wav::peak_frequency(&samples, PCM_RATE).expect("a tone");
        assert!((hz - 660.0).abs() < 2.0, "{hz}");
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.02, "{peak}");
        assert!(pcm(&sim_core::wav::encode_s16(48_000, 1, &[])).expect_err("refused").contains("no samples"));
        assert!(pcm(b"not a wav").is_err());
    }

    #[test]
    fn set_writes_the_source_and_off_takes_it_away() {
        let dir = scratch("simee-mic-set");
        let mic = dir.join("mic");
        set(&mic, Scope::Device, &Source::Tone { hz: 440.0, gain: 0.5 }).expect("tone");
        assert_eq!(std::fs::read_to_string(mic.join("device.mic")).expect("read"), "simee-mic 1\nsource tone\nhz 440\ngain 0.5\n");

        let wav = dir.join("tone.wav");
        std::fs::write(&wav, sim_core::wav::encode_s16(48_000, 1, &sim_core::wav::tone_s16(330.0, 48_000, 1, 0.5, 0.5))).expect("wav");
        let app = Scope::App("dev.simee.research.mic");
        set(&mic, app, &Source::File { path: wav.clone(), gain: 1.0 }).expect("file");
        let text = std::fs::read_to_string(mic.join("app-dev.simee.research.mic.mic")).expect("read");
        let pcm_path = text.lines().find_map(|l| l.strip_prefix("pcm ")).map(PathBuf::from).expect("pcm line");
        assert_eq!(std::fs::metadata(&pcm_path).expect("pcm").len(), 24_000 * 4);
        // Silence for the app: its samples go, the device's tone stays.
        set(&mic, app, &Source::Silence).expect("silence");
        assert!(!pcm_path.exists());
        assert!(mic.join("device.mic").is_file());
        set(&mic, app, &Source::Off).expect("off");
        assert!(!mic.join("app-dev.simee.research.mic.mic").exists());
        // Off twice is still off.
        set(&mic, app, &Source::Off).expect("off again");
        // A missing WAV is an error that names it, and writes nothing.
        let e = set(&mic, Scope::Device, &Source::File { path: dir.join("none.wav"), gain: 1.0 }).expect_err("refused");
        assert!(e.contains("none.wav"), "{e}");
        assert!(std::fs::read_to_string(mic.join("device.mic")).expect("read").contains("source tone"));
    }

    #[test]
    fn a_launch_carries_the_shims_environment_only_when_a_source_applies() {
        let dir = scratch("simee-mic-launch");
        let mic = dir.join("mic");
        assert_eq!(launch_env(&mic, "com.example.a"), None);
        set(&mic, Scope::App("com.example.a"), &Source::Silence).expect("set");
        let env = launch_env(&mic, "com.example.a").expect("applies");
        assert!(env.contains(&(DIR_ENV.to_owned(), mic.display().to_string())));
        assert!(env.contains(&(BUNDLE_ENV.to_owned(), "com.example.a".to_owned())));
        assert_eq!(env, shim_env(&mic.display().to_string(), "com.example.a"));
        assert_eq!(launch_env(&mic, "com.example.b"), None);
        set(&mic, Scope::Device, &Source::Silence).expect("set");
        assert!(launch_env(&mic, "com.example.b").is_some());
    }

    #[test]
    fn describe_names_what_the_source_has() {
        assert_eq!(Source::Tone { hz: 660.0, gain: 0.5 }.describe(), json!({"source": "tone", "hz": 660.0, "gain": 0.5, "path": null}));
        assert_eq!(Source::Silence.describe(), json!({"source": "silence", "hz": null, "gain": null, "path": null}));
    }
}
