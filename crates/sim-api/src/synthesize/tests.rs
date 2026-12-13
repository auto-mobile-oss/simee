use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::json;
use sim_core::scratch::Scratch;

use super::*;

/// A fake `espeak-ng` in `dir/bin`: writes a 1 s mono 8 kHz WAV to the `-w` file, and records its
/// arguments, one per line, in `dir/args`.
fn fake_engine(dir: &Path, body: &str) -> std::ffi::OsString {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let exe = bin.join("espeak-ng");
    std::fs::write(&exe, format!("#!/bin/sh\n{body}\n")).expect("script");
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    bin.into_os_string()
}

fn wav_writer(dir: &Path) -> String {
    let wav = dir.join("one-second.wav");
    std::fs::write(&wav, sim_core::wav::encode_s16(8_000, 1, &vec![100i16; 8_000])).expect("wav");
    format!(
        "printf '%s\\n' \"$@\" > '{args}'\nout=\"$2\"\ncp '{wav}' \"$out\"\necho run >> '{runs}'",
        args = dir.join("args").display(),
        wav = wav.display(),
        runs = dir.join("runs").display()
    )
}

fn call_with(search: &OsStr, dir: &Path, p: Value) -> Result<Value, String> {
    run(&p, Some(search), &dir.join("cache"))
}

#[test]
fn a_phrase_is_spoken_through_an_argv_list_and_the_duration_comes_from_the_wav() {
    let dir = Scratch::new("synth-ok");
    let bin = fake_engine(&dir, &wav_writer(&dir));
    let out = dir.join("hi.wav");
    // A text that starts with `-` and holds shell syntax.
    let text = "-h; touch pwned $(id)";
    let got =
        call_with(&bin, &dir, json!({"text": text, "path": out.display().to_string(), "voice": "en+f3", "rate": 150})).expect("speaks");
    assert_eq!(got["duration_ms"], 1_000);
    assert_eq!(got["engine"], "espeak-ng");
    assert_eq!(got["voice"], "en+f3");
    assert_eq!(got["rate"], 150);
    assert_eq!(got["cached"], false);
    assert_eq!(got["path"], out.display().to_string());
    assert!(out.is_file());
    assert!(!dir.join("pwned").exists());
    let args = std::fs::read_to_string(dir.join("args")).expect("args");
    let cached = std::fs::read_dir(dir.join("cache")).expect("cache").next().expect("one file").expect("entry").path();
    assert_eq!(args.lines().collect::<Vec<_>>()[0], "-w");
    assert_eq!(&args.lines().skip(2).collect::<Vec<_>>()[..], ["-v", "en+f3", "-s", "150", "--", text]);
    assert!(cached.extension().is_some_and(|e| e == "wav"));
}

#[test]
fn the_same_phrase_is_not_synthesized_twice_and_a_different_voice_is() {
    let dir = Scratch::new("synth-cache");
    let bin = fake_engine(&dir, &wav_writer(&dir));
    let ask = |name: &str, voice: &str| {
        call_with(&bin, &dir, json!({"text": "approve it", "path": dir.join(name).display().to_string(), "voice": voice}))
    };
    assert_eq!(ask("a.wav", "en-us").expect("first")["cached"], false);
    let second = ask("b.wav", "en-us").expect("second");
    assert_eq!((second["cached"].clone(), second["duration_ms"].clone()), (json!(true), json!(1_000)));
    assert!(dir.join("b.wav").is_file());
    assert_eq!(ask("c.wav", "de").expect("third")["cached"], false);
    assert_eq!(std::fs::read_to_string(dir.join("runs")).expect("runs").lines().count(), 2);
}

#[test]
fn a_cached_phrase_needs_no_engine() {
    let dir = Scratch::new("synth-cached-no-engine");
    let bin = fake_engine(&dir, &wav_writer(&dir));
    let p = json!({"text": "hi", "path": dir.join("a.wav").display().to_string()});
    call_with(&bin, &dir, p.clone()).expect("first");
    let none = dir.join("empty");
    assert_eq!(call_with(none.as_os_str(), &dir, p).expect("from cache")["cached"], true);
}

#[test]
fn a_missing_engine_says_what_to_install() {
    let dir = Scratch::new("synth-missing");
    let empty = dir.join("empty");
    let e =
        call_with(empty.as_os_str(), &dir, json!({"text": "hi", "path": dir.join("a.wav").display().to_string()})).expect_err("no engine");
    assert!(e.starts_with("unsupported: "), "{e}");
    assert!(e.contains("espeak-ng") && e.contains("apt install espeak-ng"), "{e}");
    assert!(!dir.join("a.wav").exists());
}

#[test]
fn an_engine_that_fails_or_writes_no_wav_is_an_error_and_leaves_nothing_cached() {
    let dir = Scratch::new("synth-fail");
    let bin = fake_engine(&dir, "echo 'no such voice' >&2; exit 3");
    let p = json!({"text": "hi", "path": dir.join("a.wav").display().to_string()});
    let e = call_with(&bin, &dir, p.clone()).expect_err("fails");
    assert!(e.contains("espeak-ng failed") && e.contains("no such voice"), "{e}");
    let bin = fake_engine(&dir, "echo junk > \"$2\"");
    let e = call_with(&bin, &dir, p).expect_err("not a wav");
    assert!(e.contains("not a RIFF/WAVE"), "{e}");
    let left = std::fs::read_dir(dir.join("cache")).map(|d| d.count()).unwrap_or(0);
    assert_eq!(left, 0);
}

#[test]
fn bad_requests_are_refused_before_any_engine_runs() {
    let dir = Scratch::new("synth-bad");
    let bin = fake_engine(&dir, &wav_writer(&dir));
    let path = dir.join("a.wav").display().to_string();
    for (p, want) in [
        (json!({"path": path}), "missing string parameter `text`"),
        (json!({"text": "hi"}), "missing string parameter `path`"),
        (json!({"text": " ", "path": path}), "text is empty"),
        (json!({"text": "hi", "path": "a.wav"}), "give an absolute path"),
        (json!({"text": "hi", "path": path, "voice": "--stdin"}), "voice"),
        (json!({"text": "hi", "path": path, "rate": 5}), "rate 5"),
        (json!({"text": "hi", "path": path, "rate": "fast"}), "rate"),
    ] {
        let e = call_with(&bin, &dir, p.clone()).expect_err("refused");
        assert!(e.contains(want), "{p}: {e}");
    }
    assert!(!dir.join("runs").exists());
}

#[test]
fn concurrent_calls_for_one_phrase_each_leave_a_whole_cached_wav() {
    let dir = Scratch::new("synth-concurrent");
    // A slow engine, so the calls overlap: each writes its WAV in two steps.
    let wav = dir.join("one-second.wav");
    std::fs::write(&wav, sim_core::wav::encode_s16(8_000, 1, &vec![100i16; 8_000])).expect("wav");
    let body = format!("head -c 100 '{w}' > \"$2\"\nsleep 0.3\ncp '{w}' \"$2\"", w = wav.display());
    let bin = fake_engine(&dir, &body);
    let cache = dir.join("cache");
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let (bin, cache, out) = (bin.clone(), cache.clone(), dir.join(format!("o{i}.wav")));
            std::thread::spawn(move || run(&json!({"text": "same phrase", "path": out.display().to_string()}), Some(&bin), &cache))
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().expect("thread").expect("speaks")["duration_ms"], 1_000);
    }
    let files: Vec<_> = std::fs::read_dir(&cache).expect("cache").map(|e| e.expect("entry").path()).collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(std::fs::read(&files[0]).expect("read"), std::fs::read(&wav).expect("read"));
}

#[test]
fn a_path_inside_the_cache_is_refused_and_a_chatty_engine_does_not_stall() {
    let dir = Scratch::new("synth-cache-path");
    let wav = dir.join("one-second.wav");
    std::fs::write(&wav, sim_core::wav::encode_s16(8_000, 1, &vec![100i16; 8_000])).expect("wav");
    // 200 KiB on stderr, over the pipe's buffer, then success.
    let body = format!("head -c 200000 /dev/zero | tr '\\0' x >&2\ncp '{}' \"$2\"", wav.display());
    let bin = fake_engine(&dir, &body);
    let started = Instant::now();
    call_with(&bin, &dir, json!({"text": "hi", "path": dir.join("a.wav").display().to_string()})).expect("speaks");
    assert!(started.elapsed() < Duration::from_secs(20));
    let cached = std::fs::read_dir(dir.join("cache")).expect("cache").next().expect("one").expect("entry").path();
    let e = call_with(&bin, &dir, json!({"text": "hi", "path": cached.display().to_string()})).expect_err("refused");
    assert!(e.contains("speech cache"), "{e}");
}

#[test]
fn a_candidate_that_is_not_executable_is_skipped() {
    let dir = Scratch::new("synth-noexec");
    let bin = fake_engine(&dir, "exit 0");
    std::fs::set_permissions(Path::new(&bin).join("espeak-ng"), std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let e = call_with(&bin, &dir, json!({"text": "hi", "path": dir.join("a.wav").display().to_string()})).expect_err("none");
    assert!(e.starts_with("unsupported: "), "{e}");
}
