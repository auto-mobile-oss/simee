//! `mic_source` (#2948, #2520): what a device's microphone hears. The parameters and the reply are
//! the same on both platforms ([`sim_core::mic`]); iOS plays the source in the app through simee's
//! shim (`app_shim.rs`), Android in emu's sound card, through its console ([`android`]).

use serde_json::{Value, json};
use sim_core::mic::{Play, Source, State};

use crate::params::{opt_bool, str_param};

/// The source a call sets and how it plays; `None` when it names no source, which reads.
pub(crate) fn params(p: &Value) -> Result<Option<(Source, Play)>, String> {
    const OF_A_SOURCE: [&str; 6] = ["hz", "gain", "path", "loop", "delay_ms", "duration_ms"];
    let given = |key: &&str| p.get(*key).is_some_and(|v| !v.is_null());
    let Some(kind) = str_param(p, "source") else {
        return match OF_A_SOURCE.iter().find(|k| given(k)) {
            Some(key) => Err(format!("`{key}` needs `source` (off, silence, tone or file); with no source the call reads what is set")),
            None => Ok(None),
        };
    };
    let number = |key: &str| match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| format!("`{key}` must be a number")),
    };
    let whole = |key: &str| match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("`{key}` must be a whole number of milliseconds")),
    };
    let source = Source::parse(kind, number("hz")?, number("gain")?, str_param(p, "path"))?;
    if let Some(key) = OF_A_SOURCE[3..].iter().find(|k| source == Source::Off && given(k)) {
        return Err(format!("`{key}` doesn't apply to source off"));
    }
    Ok(Some((source, Play::parse(opt_bool(p, "loop")?, whole("delay_ms")?, whole("duration_ms")?)?)))
}

/// A source and its play as a reply: `{source, hz, gain, path, loop, delay_ms, duration_ms}`.
pub(crate) fn describe(source: &Source, play: Play) -> Value {
    let mut out = source.describe();
    let on = *source != Source::Off;
    out["loop"] = json!(on.then_some(play.looped));
    out["delay_ms"] = json!(on.then_some(play.delay_ms));
    out["duration_ms"] = json!(play.duration_ms);
    out
}

/// `mic_source` on Android: emu plays the source into its sound card's capture. The guest has one
/// microphone, so a source is every app's.
pub(crate) fn android(d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    if str_param(p, "bundle_id").is_some() {
        return Err("`bundle_id` isn't available on Android: the device has one microphone, so a source is every app's".into());
    }
    let status = match params(p)? {
        Some((source, play)) => {
            // Read here too, so a file emu can't play is refused naming the caller's path.
            if let Source::File { path, .. } = &source {
                sim_core::mic::read_file(path)?;
            }
            d.set_mic(&source, play)?
        }
        None => d.mic()?,
    };
    let mut out = describe(&status.source, status.play);
    out["bundle_id"] = Value::Null;
    out["state"] = json!(status.state.name());
    out["heard_ms"] = json!(status.heard_ms);
    out["note"] = json!(match (&status.source, status.state) {
        (Source::Off, _) => "apps record the device's own input (silence, unless it was booted with the host's audio)",
        (_, State::Waiting) => "nothing is recording: the source plays, from where it is, while an app does",
        (_, State::Ended) => "the source has played out: apps record silence until another source or off",
        _ => "every app that records hears the source",
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_sets_a_source_with_its_play_or_reads() {
        assert_eq!(params(&json!({})), Ok(None));
        let tone = params(&json!({"source": "tone", "hz": 660, "loop": false, "delay_ms": 10, "duration_ms": 20}));
        assert_eq!(tone, Ok(Some((Source::Tone { hz: 660.0, gain: 0.5 }, Play { looped: false, delay_ms: 10, duration_ms: Some(20) }))));
        for (p, why) in [
            (json!({"hz": 660}), "`hz` needs `source`"),
            (json!({"source": "tone", "hz": "loud"}), "`hz` must be a number"),
            (json!({"source": "tone", "delay_ms": 1.5}), "`delay_ms` must be a whole number"),
            (json!({"source": "off", "loop": true}), "`loop` doesn't apply"),
        ] {
            let e = params(&p).expect_err("refused");
            assert!(e.contains(why), "{p}: {e}");
        }
    }

    #[test]
    fn a_reply_says_how_the_source_plays() {
        let play = Play { looped: false, delay_ms: 5, duration_ms: None };
        let out = describe(&Source::Silence, play);
        assert_eq!(
            (&out["source"], &out["loop"], &out["delay_ms"], &out["duration_ms"]),
            (&json!("silence"), &json!(false), &json!(5), &Value::Null)
        );
        assert_eq!(describe(&Source::Off, Play::default())["loop"], Value::Null);
    }
}
