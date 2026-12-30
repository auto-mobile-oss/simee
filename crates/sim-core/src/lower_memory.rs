//! Whether an Android device starts with less memory on a host without KVM (#4837): simee's own x86-64 CPU keeps translated code,
//! and a smaller cache of it is less memory for slower app starts. `boot` and `boot_many` take `lower_memory`, a host has a setting,
//! and a caller that can put a question to a person gets one when another device runs already. Nobody else is ever asked: the
//! setting or the default holds, and the result says which. Pure; `sim-api` reads the host.

use serde_json::{Value, json};

/// The host's setting: `yes`, `no` or `ask`.
pub const ENV: &str = "SIMEE_LOWER_MEMORY";
/// The size itself, which `emu` reads. Whoever set it has chosen, and nothing here changes it.
pub const SIZE_ENV: &str = "EMU_X86_CODE_CACHE_MB";
/// `emu`'s flag for the size.
pub const FLAG: &str = "-code-cache-mb";
/// The MiB of translated code a device keeps with less memory. It is 512 without.
pub const LOWER_MB: &str = "256";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Yes,
    No,
    /// Ask when another device runs. A caller that gives this can show a question and call again.
    Ask,
}

impl Choice {
    pub const NAMES: [&'static str; 3] = ["yes", "no", "ask"];

    pub fn parse(s: &str) -> Option<Choice> {
        match s {
            "yes" => Some(Choice::Yes),
            "no" => Some(Choice::No),
            "ask" => Some(Choice::Ask),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Choice::Yes => "yes",
            Choice::No => "no",
            Choice::Ask => "ask",
        }
    }
}

/// `value`, given as `what`. Unset and empty are none.
pub fn choice(what: &str, value: Option<&str>) -> Result<Option<Choice>, String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(v) => Choice::parse(v).map(Some).ok_or_else(|| format!("{what} is {v:?}; use yes, no or ask")),
    }
}

/// What the host says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Host {
    /// Guests run on simee's own x86-64 CPU.
    pub software: bool,
    /// [`ENV`].
    pub configured: Option<Choice>,
    /// [`SIZE_ENV`] is set.
    pub size_set: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Start, with less memory or not, for this reason.
    Start { lower: bool, why: String },
    /// Start nothing yet: a person has to say.
    Question,
}

/// Decides for a start that `asked`. `several`: with it more than one device runs.
pub fn decide(asked: Option<Choice>, host: Host, several: bool) -> Answer {
    let start = |lower, why: &str| Answer::Start { lower, why: why.to_owned() };
    if !host.software {
        return start(false, "it changes nothing here: only guests on simee's own x86-64 CPU keep translated code");
    }
    if host.size_set {
        return start(false, &format!("{SIZE_ENV} has the size"));
    }
    match (asked, host.configured) {
        (Some(Choice::Yes), _) => start(true, "the call's lower_memory"),
        (Some(Choice::No), _) => start(false, "the call's lower_memory"),
        (_, Some(Choice::Yes)) => start(true, ENV),
        (_, Some(Choice::No)) => start(false, ENV),
        (Some(Choice::Ask), _) if several => Answer::Question,
        _ => start(false, "the default"),
    }
}

/// What a call that got [`Answer::Question`] returns. Nothing was started.
pub fn question(running: &[String], starting: &[String]) -> Value {
    let already = match running {
        [] => String::new(),
        [one] => format!("{one} runs already. "),
        many => format!("{} devices run already. ", many.len()),
    };
    let what = match starting {
        [one] => one.clone(),
        many => format!("these {} devices", many.len()),
    };
    let each = if starting.len() == 1 { "It takes" } else { "Each takes" };
    json!({
        "booted": false,
        "question": {
            "parameter": "lower_memory",
            "text": format!("{already}Start {what} with less memory? {each} some 440 MiB less, and apps open about 20% slower."),
            "running": running,
            "answers": [
                {"lower_memory": "yes", "text": "less memory, slower app starts"},
                {"lower_memory": "no", "text": "more memory, faster app starts"},
            ],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOFT: Host = Host { software: true, configured: None, size_set: false };

    fn lower(asked: Option<Choice>, host: Host, several: bool) -> (bool, String) {
        match decide(asked, host, several) {
            Answer::Start { lower, why } => (lower, why),
            Answer::Question => panic!("a question for {asked:?} {host:?}"),
        }
    }

    #[test]
    fn only_a_caller_that_said_ask_gets_a_question_and_only_beside_another_device() {
        assert_eq!(decide(Some(Choice::Ask), SOFT, true), Answer::Question);
        assert_eq!(decide(Some(Choice::Ask), Host { configured: Some(Choice::Ask), ..SOFT }, true), Answer::Question);
        assert_eq!(lower(Some(Choice::Ask), SOFT, false), (false, "the default".into()));
        for configured in [None, Some(Choice::Ask)] {
            assert_eq!(lower(None, Host { configured, ..SOFT }, true), (false, "the default".into()), "{configured:?}");
        }
    }

    #[test]
    fn the_call_wins_over_the_setting_and_the_setting_over_the_question() {
        for several in [false, true] {
            for (configured, on) in [(Choice::Yes, true), (Choice::No, false)] {
                let host = Host { configured: Some(configured), ..SOFT };
                assert_eq!(lower(None, host, several), (on, ENV.into()));
                assert_eq!(lower(Some(Choice::Ask), host, several), (on, ENV.into()));
                assert_eq!(lower(Some(Choice::Yes), host, several), (true, "the call's lower_memory".into()));
                assert_eq!(lower(Some(Choice::No), host, several), (false, "the call's lower_memory".into()));
            }
        }
    }

    #[test]
    fn nothing_changes_where_there_is_no_translated_code_or_its_size_is_set() {
        for asked in [None, Some(Choice::Yes), Some(Choice::Ask)] {
            let kvm = Host { software: false, configured: Some(Choice::Yes), size_set: false };
            assert!(!lower(asked, kvm, true).0);
            let (on, why) = lower(asked, Host { size_set: true, configured: Some(Choice::Yes), ..SOFT }, true);
            assert!(!on && why.starts_with(SIZE_ENV), "{why}");
        }
    }

    #[test]
    fn a_setting_is_one_of_three_words() {
        for c in [Choice::Yes, Choice::No, Choice::Ask] {
            assert_eq!(choice(ENV, Some(c.name())), Ok(Some(c)));
            assert!(Choice::NAMES.contains(&c.name()));
        }
        assert_eq!((choice(ENV, None), choice(ENV, Some(" "))), (Ok(None), Ok(None)));
        assert_eq!(choice(ENV, Some("true")), Err("SIMEE_LOWER_MEMORY is \"true\"; use yes, no or ask".into()));
    }

    #[test]
    fn the_question_names_the_devices_and_both_answers() {
        let q = question(&["a".into()], &["b".into()]);
        assert_eq!(q["booted"], false);
        let text = q["question"]["text"].as_str().expect("text");
        assert!(text.starts_with("a runs already. Start b with less memory? It takes some 440 MiB less"), "{text}");
        let answers: Vec<_> = q["question"]["answers"].as_array().expect("answers").iter().map(|a| a["lower_memory"].clone()).collect();
        assert_eq!(answers, ["yes", "no"]);
        let many = question(&[], &["b".into(), "c".into()]);
        assert!(many["question"]["text"].as_str().expect("text").starts_with("Start these 2 devices with less memory? Each takes"));
    }
}
