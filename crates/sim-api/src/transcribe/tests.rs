use serde_json::json;
use sim_core::wav::{encode_s16, tone_s16};

use super::*;

/// Records what it was given and answers two segments.
#[derive(Default)]
struct Fake {
    got: Vec<(usize, Option<String>)>,
    fail: Option<String>,
}

impl Transcriber for Fake {
    fn transcribe(&mut self, speech: &[f32], language: Option<&str>) -> Result<Vec<Segment>, String> {
        self.got.push((speech.len(), language.map(str::to_owned)));
        if let Some(e) = &self.fail {
            return Err(e.clone());
        }
        Ok(vec![
            Segment { start_ms: 0, end_ms: 1_000, text: " Hello there.".into() },
            Segment { start_ms: 1_000, end_ms: 2_000, text: " General Kenobi. ".into() },
            Segment { start_ms: 2_000, end_ms: 2_500, text: "  ".into() },
        ])
    }
}

fn wav(dir: &std::path::Path, rate: u32, channels: u16, seconds: f64) -> String {
    let path = dir.join("speech.wav");
    std::fs::write(&path, encode_s16(rate, channels, &tone_s16(440.0, rate, channels, seconds, 0.5))).expect("write");
    path.display().to_string()
}

fn tiny() -> &'static Model {
    whisper::model(whisper::DEFAULT_MODEL).expect("pinned")
}

#[test]
fn a_capture_reaches_the_engine_as_16k_mono_and_its_segments_come_back_joined() {
    let dir = sim_core::scratch::Scratch::new("transcribe-ok");
    let path = wav(&dir, 48_000, 2, 2.0);
    let mut fake = Fake::default();
    let r = run(&mut fake, tiny(), &json!({"path": path})).expect("transcribed");
    assert_eq!(fake.got.len(), 1);
    assert!((31_998..=32_000).contains(&fake.got[0].0), "2 s at 16 kHz mono: {}", fake.got[0].0);
    assert_eq!(fake.got[0].1, None, "no language named");
    assert_eq!(r["text"], "Hello there. General Kenobi.", "trimmed, joined, the blank segment left out");
    assert_eq!(
        r["segments"],
        json!([
            {"start_ms": 0, "end_ms": 1000, "text": "Hello there."},
            {"start_ms": 1000, "end_ms": 2000, "text": "General Kenobi."}
        ])
    );
    assert_eq!(r["model"], "tiny.en");
    assert_eq!(r["duration_ms"], 2000);
    assert_eq!(r["sample_rate"], 48_000, "the file's own rate");
    assert!(r["elapsed_ms"].is_u64());
}

#[test]
fn an_english_only_model_takes_en_and_refuses_another_language() {
    let dir = sim_core::scratch::Scratch::new("transcribe-lang");
    let path = wav(&dir, 16_000, 1, 0.5);
    let mut fake = Fake::default();
    run(&mut fake, tiny(), &json!({"path": path, "language": "EN"})).expect("en");
    assert_eq!(fake.got[0].1.as_deref(), Some("en"), "lowercased");
    let e = run(&mut fake, tiny(), &json!({"path": path, "language": "fr"})).expect_err("fr");
    assert!(e.contains("tiny.en is English only"), "{e}");
    let e = run(&mut fake, tiny(), &json!({"path": path, "language": "english"})).expect_err("not a code");
    assert!(e.contains("ISO 639-1"), "{e}");
    assert_eq!(fake.got.len(), 1, "the engine never ran for a refused language");
}

#[test]
fn bad_input_is_refused_before_the_engine_runs() {
    let dir = sim_core::scratch::Scratch::new("transcribe-bad");
    let mut fake = Fake::default();
    assert!(run(&mut fake, tiny(), &json!({})).expect_err("no path").contains("path"));
    let missing = dir.join("missing.wav").display().to_string();
    assert!(run(&mut fake, tiny(), &json!({"path": missing})).expect_err("missing").contains("missing.wav"));
    let not_wav = dir.join("notes.txt");
    std::fs::write(&not_wav, "hello").expect("write");
    let e = run(&mut fake, tiny(), &json!({"path": not_wav.display().to_string()})).expect_err("not a WAV");
    assert!(e.contains("notes.txt") && e.contains("not a RIFF/WAVE file"), "{e}");
    let silent = dir.join("empty.wav");
    std::fs::write(&silent, encode_s16(16_000, 1, &[])).expect("write");
    let r = run(&mut fake, tiny(), &json!({"path": silent.display().to_string()})).expect("empty");
    assert_eq!((r["text"].as_str(), r["segments"].as_array().map(Vec::len)), (Some(""), Some(0)), "no audio, no text");
    assert!(fake.got.is_empty(), "{:?}", fake.got);
}

#[test]
fn a_relative_path_is_refused() {
    let mut fake = Fake::default();
    let e = run(&mut fake, tiny(), &json!({"path": "speech.wav"})).expect_err("relative");
    assert!(e.contains("speech.wav: give an absolute path"), "{e}");
    assert!(fake.got.is_empty());
}

#[test]
fn a_directory_is_refused() {
    let dir = sim_core::scratch::Scratch::new("transcribe-dir");
    let mut fake = Fake::default();
    let e = run(&mut fake, tiny(), &json!({"path": dir.display().to_string()})).expect_err("directory");
    assert!(e.contains("not a regular file"), "{e}");
    assert!(fake.got.is_empty());
}

/// `/dev/zero` passes any size check and never ends; a FIFO would block the open waiting for a writer.
#[cfg(unix)]
#[test]
fn a_device_or_fifo_is_refused_without_reading_it() {
    let mut fake = Fake::default();
    let e = run(&mut fake, tiny(), &json!({"path": "/dev/zero"})).expect_err("device");
    assert!(e.contains("/dev/zero: not a regular file"), "{e}");
    let dir = sim_core::scratch::Scratch::new("transcribe-fifo");
    let fifo = dir.join("speech.wav");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().expect("mkfifo").success());
    let e = run(&mut fake, tiny(), &json!({"path": fifo.display().to_string()})).expect_err("fifo");
    assert!(e.contains("not a regular file"), "{e}");
    assert!(fake.got.is_empty());
}

#[test]
fn a_file_over_the_byte_cap_is_refused_before_it_is_read() {
    let dir = sim_core::scratch::Scratch::new("transcribe-big");
    let path = dir.join("big.wav");
    // Sparse: set_len past the cap writes nothing.
    std::fs::File::create(&path).and_then(|f| f.set_len(MAX_BYTES + 1)).expect("sparse file");
    let mut fake = Fake::default();
    let e = run(&mut fake, tiny(), &json!({"path": path.display().to_string()})).expect_err("too big");
    assert!(e.contains(&format!("{} bytes is more than audio_transcribe reads", MAX_BYTES + 1)), "{e}");
    // A small cap: one byte past it is refused, exactly at it is read whole.
    std::fs::write(&path, [0u8; 11]).expect("write");
    let e = crate::params::read_capped(&path.display().to_string(), 10, "audio_transcribe").expect_err("past the cap");
    assert!(e.contains("11 bytes is more than audio_transcribe reads (10)"), "{e}");
    assert_eq!(crate::params::read_capped(&path.display().to_string(), 11, "audio_transcribe").expect("at the cap").len(), 11);
    assert!(fake.got.is_empty());
}

#[test]
fn audio_longer_than_the_cap_is_refused() {
    let dir = sim_core::scratch::Scratch::new("transcribe-long");
    let path = dir.join("long.wav");
    // 8 kHz mono keeps the file small; the cap is on duration.
    std::fs::write(&path, encode_s16(8_000, 1, &vec![0; 8_000 * (MAX_SECONDS as usize + 1)])).expect("write");
    let mut fake = Fake::default();
    let e = run(&mut fake, tiny(), &json!({"path": path.display().to_string()})).expect_err("too long");
    assert!(e.contains("601 s") && e.contains("600 s"), "{e}");
    assert!(fake.got.is_empty());
}

#[test]
fn an_engine_error_is_the_answer() {
    let dir = sim_core::scratch::Scratch::new("transcribe-fail");
    let path = wav(&dir, 16_000, 1, 0.5);
    let mut fake = Fake { fail: Some("model.safetensors: sha256 mismatch".into()), ..Fake::default() };
    assert_eq!(run(&mut fake, tiny(), &json!({"path": path})).expect_err("engine"), "model.safetensors: sha256 mismatch");
}

#[test]
fn an_unknown_model_is_refused_naming_the_pinned_ones() {
    let e = call("audio_transcribe", &json!({"path": "/x.wav", "model": "large-v9"})).expect_err("unknown");
    assert!(e.contains("unknown model `large-v9`") && e.contains("tiny.en"), "{e}");
}

#[cfg(not(feature = "transcribe"))]
#[test]
fn without_the_feature_the_method_says_how_to_get_it() {
    let e = crate::call_method(&mut crate::Session::default(), "audio_transcribe", &json!({"path": "/x.wav"})).expect_err("no engine");
    assert!(e.contains("--features transcribe"), "{e}");
}

#[test]
fn it_needs_no_device_and_works_for_both_platforms() {
    assert_eq!(crate::platforms("audio_transcribe"), sim_core::platform::Platform::ALL);
    assert!(crate::METHODS.iter().any(|(m, params, _)| *m == "audio_transcribe" && params.contains("path")));
}

/// The real engine on a real recording: `SIMEE_TRANSCRIBE_WAV` names a WAV and
/// `SIMEE_TRANSCRIBE_EXPECT` words it says (case and punctuation aside). Fetches the model (151 MB)
/// into the state directory on first run.
#[cfg(feature = "transcribe")]
#[test]
#[ignore = "fetches the Whisper model; needs SIMEE_TRANSCRIBE_WAV and SIMEE_TRANSCRIBE_EXPECT"]
fn whisper_transcribes_a_recording() {
    let (Ok(path), Ok(expect)) = (std::env::var("SIMEE_TRANSCRIBE_WAV"), std::env::var("SIMEE_TRANSCRIBE_EXPECT")) else {
        panic!("set SIMEE_TRANSCRIBE_WAV and SIMEE_TRANSCRIBE_EXPECT");
    };
    let r = call("audio_transcribe", &json!({"path": path})).expect("transcribed");
    let words = |s: &str| s.to_lowercase().chars().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>();
    let got = words(r["text"].as_str().expect("text"));
    assert!(got.contains(&words(&expect)), "{r}");
}

/// What the device would say, in words Whisper writes the way they're spelled (no numerals or
/// abbreviations, which are the same words written differently, not errors).
#[cfg(feature = "transcribe")]
const PHRASES: [&str; 8] = [
    "Your order has been placed and will arrive on Thursday.",
    "Turn left at the next intersection and stay on the highway.",
    "Your next appointment is tomorrow at the dentist office.",
    "Please say the name of the person you would like to call.",
    "I could not find any results for that search.",
    "Your battery is low, so please connect the charger soon.",
    "Playing your favorite songs from the morning playlist.",
    "The meeting has been moved to the large room on the second floor.",
];

/// Speech synthesized on this host, the way `audio_speak` does it on a Mac, to a WAV file: `espeak-ng`
/// where it is installed (Linux), `say` on macOS.
#[cfg(feature = "transcribe")]
fn speak_to_wav(text: &str, out: &std::path::Path) -> Result<(), String> {
    let run = |cmd: &mut std::process::Command| cmd.output().map_err(|e| e.to_string());
    let o = if cfg!(target_os = "macos") {
        run(std::process::Command::new("say").args(["-o"]).arg(out).args(["--data-format=LEI16@22050", "--file-format=WAVE", text]))?
    } else {
        run(std::process::Command::new("espeak-ng").args(["-v", "en-us", "-s", "140", "-w"]).arg(out).arg(text))
            .map_err(|e| format!("espeak-ng (apt install espeak-ng): {e}"))?
    };
    if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).into_owned()) }
}

/// The acceptance for #2952: speech round-trips to the same words, word error rate under 10%, with
/// tiny.en. Also prints the transcription time per second of audio for 3 rounds (the model is
/// loaded per call and is not in `elapsed_ms`).
///
/// ```text
/// cargo test --release -p simee-api --features transcribe -- --ignored --nocapture whisper_round_trip
/// ```
///
/// Needs `espeak-ng` (Linux) or `say` (macOS), and fetches the model (151 MB) on first run.
#[cfg(feature = "transcribe")]
#[test]
#[ignore = "fetches the Whisper model and needs espeak-ng or say"]
fn whisper_round_trip_word_error_rate_is_under_ten_percent() {
    let dir = sim_core::scratch::Scratch::new("transcribe-wer");
    let mut tally = sim_core::wer::Tally::default();
    let (mut ms, mut audio_ms) = (Vec::new(), Vec::new());
    for round in 0..3 {
        let (mut round_ms, mut round_audio) = (0u64, 0u64);
        for (i, phrase) in PHRASES.iter().enumerate() {
            let path = dir.join(format!("phrase-{i}.wav"));
            speak_to_wav(phrase, &path).expect("synthesized");
            let r = call("audio_transcribe", &json!({"path": path.display().to_string()})).expect("transcribed");
            let heard = r["text"].as_str().expect("text");
            if round == 0 {
                tally.add(phrase, heard);
                println!("{phrase:?} -> {heard:?} (WER {:.0}%)", sim_core::wer::rate(phrase, heard) * 100.0);
            }
            round_ms += r["elapsed_ms"].as_u64().expect("elapsed_ms");
            round_audio += r["duration_ms"].as_u64().expect("duration_ms");
        }
        println!(
            "round {round}: {round_ms} ms for {round_audio} ms of audio = {:.2} s per audio second",
            round_ms as f64 / round_audio as f64
        );
        ms.push(round_ms);
        audio_ms.push(round_audio);
    }
    ms.sort_unstable();
    let median = ms[1] as f64 / audio_ms[1] as f64;
    println!(
        "word error rate {:.1}% ({} errors in {} words); median {median:.2} s per audio second",
        tally.rate() * 100.0,
        tally.errors,
        tally.words
    );
    assert!(tally.rate() < 0.10, "word error rate {:.1}%", tally.rate() * 100.0);
}
