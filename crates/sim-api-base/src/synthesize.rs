//! `audio_synthesize` (#2950): text spoken by the host's speech engine into a WAV file. Needs no
//! device: the file is what `audio_speak` will inject as microphone input.
//!
//! Linux runs `espeak-ng` (found on `PATH`, started with an argv list, never through a shell) and
//! answers `unsupported` naming the package when it isn't installed. macOS and Windows answer
//! `unsupported` for now. A phrase's WAV is kept under simee's state directory by a hash of its
//! engine, voice, rate and text, so a test run doesn't synthesize the same phrase twice.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::speech::{self, DEFAULT_RATE, DEFAULT_VOICE};

use crate::params::{need_str, opt_u64, str_param};

pub const METHODS: &[&str] = &["audio_synthesize"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The engine's name in the result.
const ENGINE: &str = "espeak-ng";

/// How long the engine may run: a phrase of [`speech::MAX_TEXT`] bytes takes a fraction of this.
const TIMEOUT: Duration = Duration::from_secs(60);

pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    debug_assert_eq!(method, "audio_synthesize");
    let os = std::env::consts::OS;
    if !cfg!(target_os = "linux") {
        // What the call asks is still checked, so a wrong call reads the same on every host.
        let _ = request(p)?;
        return Err(format!(
            "unsupported: audio_synthesize has no speech engine on {os} yet (macOS AVSpeechSynthesizer and Windows speech are #2950); \
             it runs on Linux with espeak-ng"
        ));
    }
    let cache = sim_core::state_dir::state_dir()
        .ok_or("audio_synthesize: no state directory to cache speech in (set SIMEE_STATE_DIR)")?
        .join("speech");
    run(p, std::env::var_os("PATH").as_deref(), &cache)
}

/// Numbers the temp files, so two calls for one phrase in one process never share one.
static CALLS: AtomicU64 = AtomicU64::new(0);

/// What a call asks, checked.
struct Request<'a> {
    text: &'a str,
    path: &'a str,
    voice: &'a str,
    rate: u32,
}

fn request(p: &Value) -> Result<Request<'_>, String> {
    let text = speech::check_text(need_str(p, "text")?)?;
    let path = need_str(p, "path")?;
    if !Path::new(path).is_absolute() {
        return Err(format!("{path}: give an absolute path"));
    }
    let voice = str_param(p, "voice").unwrap_or(DEFAULT_VOICE);
    speech::check_voice(voice)?;
    let rate = match opt_u64(p, "rate") {
        Some(r) => speech::check_rate(u32::try_from(r).unwrap_or(u32::MAX))?,
        None if p.get("rate").is_some_and(|v| !v.is_null()) => return Err("rate: a whole number of words per minute".into()),
        None => DEFAULT_RATE,
    };
    Ok(Request { text, path, voice, rate })
}

/// Runs `audio_synthesize` with the engine searched for in `search_path` and phrases cached in `cache`.
pub fn run(p: &Value, search_path: Option<&OsStr>, cache: &Path) -> Result<Value, String> {
    let r = request(p)?;
    let key = speech::cache_key(ENGINE, r.voice, r.rate, r.text);
    let cached = cache.join(format!("{key}.wav"));
    let hit = duration_of(&cached).ok();
    let duration_ms = match hit {
        Some(ms) => ms,
        None => {
            let exe = find(search_path).ok_or_else(|| {
                "unsupported: audio_synthesize needs espeak-ng on PATH; install it (`apt install espeak-ng`, `dnf install espeak-ng`, \
                 `pacman -S espeak-ng` or `brew install espeak-ng`)"
                    .to_owned()
            })?;
            std::fs::create_dir_all(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
            let tmp = cache.join(format!("{key}.{}.{}.tmp", std::process::id(), CALLS.fetch_add(1, Ordering::Relaxed)));
            let made = speak(&exe, &r, &tmp).and_then(|()| duration_of(&tmp));
            let ms = match made {
                Ok(ms) => ms,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
            };
            std::fs::rename(&tmp, &cached).map_err(|e| format!("{}: {e}", cached.display()))?;
            ms
        }
    };
    refuse_cache_target(cache, r.path)?;
    std::fs::copy(&cached, r.path).map_err(|e| format!("{}: {e}", r.path))?;
    Ok(json!({"path": r.path, "duration_ms": duration_ms, "engine": ENGINE, "voice": r.voice, "rate": r.rate, "cached": hit.is_some()}))
}

/// Refuses a `path` that is inside the cache (directly or through a link): the copy would overwrite a cached phrase.
fn refuse_cache_target(cache: &Path, path: &str) -> Result<(), String> {
    let path = Path::new(path);
    let (Ok(cache), Some(name)) = (cache.canonicalize(), path.file_name()) else { return Ok(()) };
    let dir = path.parent().and_then(|d| d.canonicalize().ok());
    let target = path.canonicalize().ok().or_else(|| dir.map(|d| d.join(name)));
    if target.is_some_and(|t| t.starts_with(&cache)) {
        return Err(format!("{}: that is in simee's speech cache; give another path", path.display()));
    }
    Ok(())
}

/// The first `espeak-ng` regular file in `search_path`.
fn find(search_path: Option<&OsStr>) -> Option<PathBuf> {
    let name = if cfg!(windows) { "espeak-ng.exe" } else { ENGINE };
    std::env::split_paths(search_path?).map(|d| d.join(name)).find(|c| c.is_file() && executable(c))
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(_: &Path) -> bool {
    true
}

fn duration_of(path: &Path) -> Result<u64, String> {
    // A phrase of at most `MAX_TEXT` bytes is a few MB of audio.
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    speech::wav_duration_ms(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Runs `exe` to write `r`'s speech to `out`.
fn speak(exe: &Path, r: &Request<'_>, out: &Path) -> Result<(), String> {
    let out = out.to_str().ok_or("the cache path isn't UTF-8")?;
    let mut child = Command::new(exe)
        .args(speech::espeak_args(r.voice, r.rate, r.text, out))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    // Read concurrently: the first 2 KiB is kept for an error, the rest is drained so a chatty engine never fills the pipe.
    let stderr = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let _ = (&mut e).take(2048).read_to_end(&mut said);
            let _ = std::io::copy(&mut e, &mut std::io::sink());
            String::from_utf8_lossy(&said).into_owned()
        })
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{ENGINE} didn't finish in {} s", TIMEOUT.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    if status.success() {
        return Ok(());
    }
    let said = stderr.and_then(|t| t.join().ok()).unwrap_or_default();
    Err(format!("{ENGINE} failed ({status}): {}", said.trim()))
}

// The fake engine is a shell script on a Unix `PATH`, and only Linux has an engine.
#[cfg(all(test, target_os = "linux"))]
mod tests;
