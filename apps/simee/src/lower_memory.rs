//! `boot` and `boot-many`'s question about less memory (#4837): asked on a terminal when the API returns one, and never anywhere
//! else, so that a script or a CI job can't wait for an answer.

use anyhow::Result;
use serde_json::{Value, json};
use sim_core::lower_memory::{Choice, ENV, choice};

/// Whether a person is there to answer, and what the environment says.
pub struct Terminal {
    pub interactive: bool,
    /// [`ENV`]'s value.
    pub configured: Option<String>,
    /// Whether this host may run guests on simee's own CPU at all: elsewhere there is nothing to ask.
    pub may_ask: bool,
}

impl Terminal {
    pub fn here() -> Terminal {
        use std::io::IsTerminal;
        // A CI job can have a terminal (`docker run -t`) with nobody at it.
        let ci = std::env::var_os("CI").is_some_and(|v| !v.is_empty() && v != "false" && v != "0");
        Terminal {
            interactive: !ci && std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
            configured: std::env::var(ENV).ok(),
            may_ask: cfg!(all(target_os = "linux", target_arch = "x86_64")),
        }
    }
}

/// `boot` with `params` and the `--lower-memory` given, and again with the answer when it returns the question.
pub fn start(
    mut params: Value,
    flag: Option<&str>,
    terminal: &Terminal,
    mut boot: impl FnMut(Value) -> Result<Value>,
    ask: impl FnOnce(&str) -> Result<Option<bool>>,
) -> Result<Value> {
    let configured = choice(ENV, terminal.configured.as_deref()).map_err(anyhow::Error::msg)?;
    let wanted = match flag.and_then(Choice::parse) {
        Some(Choice::Ask) => Some(Choice::Ask),
        Some(said) => Some(said),
        // The API reads the setting itself.
        None if matches!(configured, Some(Choice::Yes | Choice::No)) => None,
        None => terminal.may_ask.then_some(Choice::Ask),
    };
    match wanted {
        Some(Choice::Ask) if !terminal.interactive => {}
        Some(c) => params["lower_memory"] = json!(c.name()),
        None => {}
    }
    let r = boot(params.clone())?;
    let Some(text) = r["question"]["text"].as_str() else { return Ok(r) };
    // No answer (the terminal went away) is a no: what a start without the question takes.
    params["lower_memory"] = json!(if ask(text)?.unwrap_or(false) { "yes" } else { "no" });
    boot(params)
}

/// What the devices took, when the result says it.
pub fn line(r: &Value) -> Option<String> {
    let took = r.get("lower_memory")?;
    let on = if took["on"] == json!(true) { "on" } else { "off" };
    Some(format!("simee: lower memory {on} ({})", took["why"].as_str().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(interactive: bool, configured: Option<&str>) -> Terminal {
        Terminal { interactive, configured: configured.map(str::to_owned), may_ask: true }
    }

    /// The `lower_memory` of each call to an API that answers `ask` with the question, and how often a person was asked.
    fn run(flag: Option<&str>, terminal: &Terminal, answer: Option<bool>) -> (Vec<Value>, u32) {
        let (mut calls, mut asked) = (Vec::new(), 0);
        let boot = |p: Value| {
            calls.push(p["lower_memory"].clone());
            Ok(if p["lower_memory"] == "ask" { sim_core::lower_memory::question(&["a".into()], &["b".into()]) } else { json!({}) })
        };
        let ask = |text: &str| {
            assert!(text.contains("Start b with less memory?"), "{text}");
            asked += 1;
            Ok(answer)
        };
        start(json!({"device": "b"}), flag, terminal, boot, ask).expect("started");
        (calls, asked)
    }

    #[test]
    fn a_person_is_asked_once_and_the_answer_starts_the_device() {
        for flag in [None, Some("ask")] {
            for (answer, then) in [(Some(true), "yes"), (Some(false), "no"), (None, "no")] {
                assert_eq!(run(flag, &terminal(true, None), answer), (vec![json!("ask"), json!(then)], 1));
            }
        }
    }

    #[test]
    fn without_a_terminal_nothing_is_ever_asked() {
        for configured in [None, Some("ask"), Some("yes"), Some("no")] {
            for flag in [None, Some("ask")] {
                assert_eq!(run(flag, &terminal(false, configured), None), (vec![Value::Null], 0), "{configured:?} {flag:?}");
            }
            assert_eq!(run(Some("yes"), &terminal(false, configured), None), (vec![json!("yes")], 0));
        }
    }

    #[test]
    fn a_setting_or_a_flag_leaves_nothing_to_ask() {
        assert_eq!(run(None, &terminal(true, Some("yes")), None), (vec![Value::Null], 0), "the API reads it");
        assert_eq!(run(Some("no"), &terminal(true, Some("yes")), None), (vec![json!("no")], 0));
        assert_eq!(run(None, &Terminal { may_ask: false, ..terminal(true, None) }, None), (vec![Value::Null], 0));
        let bad = start(json!({}), None, &terminal(false, Some("maybe")), |_| Ok(Value::Null), |_| Ok(None));
        assert!(bad.expect_err("refused").to_string().contains("use yes, no or ask"));
    }

    #[test]
    fn the_line_says_what_a_start_took_and_why() {
        let r = json!({"lower_memory": {"on": true, "why": "SIMEE_LOWER_MEMORY"}});
        assert_eq!(line(&r).as_deref(), Some("simee: lower memory on (SIMEE_LOWER_MEMORY)"));
        assert_eq!(line(&Value::Null), None);
    }
}
