//! The CLI's way to every API method that has no subcommand of its own (#4204): `simee status-bar
//! --device booted --time 9:41` calls `status_bar`. The method's name is the hyphenated one, flags are
//! its parameters (`--min-level`, `--min_level` or `--min-level=3`), a first bare word is the `device`,
//! and each value is typed by the method's schema. Pure: the caller makes the call and prints.

use serde_json::{Map, Value, json};

/// The API method `name` (hyphens or underscores) names, if there is one.
pub fn method_for(name: &str) -> Option<&'static str> {
    let wanted = name.replace('-', "_");
    sim_api::METHODS.iter().map(|(method, ..)| *method).find(|method| *method == wanted)
}

/// The hyphenated name a CLI user types for `method`.
pub fn cli_name(method: &str) -> String {
    method.replace('_', "-")
}

/// The methods whose names are near `name`, closest first (at most three), for a typo's hint.
pub fn near(name: &str) -> Vec<String> {
    let wanted = name.replace('-', "_");
    let mut close: Vec<(usize, &str)> = sim_api::METHODS
        .iter()
        .map(|(method, ..)| (edit_distance(&wanted, method), *method))
        .filter(|(d, method)| *d <= (wanted.len() / 3).max(1) || (wanted.len() >= 3 && method.contains(wanted.as_str())))
        .collect();
    close.sort_unstable();
    close.into_iter().take(3).map(|(_, m)| cli_name(m)).collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1).min(row[j] + 1).min(diagonal + usize::from(ca != *cb));
            diagonal = above;
        }
    }
    row[b.len()]
}

/// The flags every command takes ahead of its name; after a method's name they would be
/// parameters, which no method has.
const GLOBAL_FLAGS: &[&str] = &["in-process", "verbose", "set", "state-dir", "owner"];

/// What the bare words after the device are, for the methods people type by hand (#4204). A name with
/// a `|` is one of two parameters, told apart by the word ([`which`]).
fn positional(method: &str) -> &'static [&'static str] {
    match method {
        "kill" => &["pid|bundle_id", "signal"],
        "write" => &["path", "text"],
        "rm" => &["path"],
        "clear_container" => &["path|bundle_id"],
        "ca_debug" => &["option", "on"],
        "select" => &["extent", "count"],
        _ => &[],
    }
}

/// Which of `slot`'s parameters `word` is: a number is a `pid`, what has a `/` a `path`.
fn which<'a>(slot: &'a str, word: &str) -> &'a str {
    let Some((first, other)) = slot.split_once('|') else { return slot };
    let fits = if first == "pid" { word.bytes().all(|b| b.is_ascii_digit()) } else { word.contains('/') };
    if fits { first } else { other }
}

/// `method`'s parameters from the words after its name. An unknown flag is an error that names the
/// parameters the method takes, spelled as flags.
pub fn params(method: &str, args: &[String]) -> Result<Value, String> {
    let schema = sim_api::input_schema(method).ok_or_else(|| format!("`{method}` is not an API method"))?;
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    let mut out = Map::new();
    let mut slots = positional(method).iter();
    // A `--device` anywhere: the bare words are the rest.
    let named = args.iter().any(|a| a == "--device" || a.starts_with("--device="));
    let mut words = args.iter().peekable();
    while let Some(word) = words.next() {
        let Some(flag) = word.strip_prefix("--") else {
            if props.contains_key("device") && !named && !out.contains_key("device") {
                out.insert("device".into(), json!(word));
                continue;
            }
            // A place a flag already filled is passed over.
            if let Some(slot) = slots.find(|slot| !slot.split('|').any(|k| out.contains_key(k))) {
                let key = which(slot, word);
                let ty = props.get(key).and_then(|p| p["type"].as_str()).unwrap_or("string");
                let word = match (ty, word.as_str()) {
                    ("boolean", "on") => "true",
                    ("boolean", "off") => "false",
                    (_, word) => word,
                };
                out.insert(key.to_owned(), typed(&key.replace('_', "-"), ty, Some(word.to_owned()))?);
                continue;
            }
            return Err(format!("unexpected `{word}`: `{}` takes its parameters as flags ({})", cli_name(method), flags(&props)));
        };
        let (name, inline) = match flag.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (flag, None),
        };
        let key = name.replace('-', "_");
        let Some(prop) = props.get(&key) else {
            if GLOBAL_FLAGS.contains(&name) {
                return Err(format!(
                    "`--{name}` is a global flag: put it before the method name (`simee --{name} {} ...`)",
                    cli_name(method)
                ));
            }
            let hint = near_key(&key, &props).map(|k| format!(" (did you mean `--{}`?)", k.replace('_', "-"))).unwrap_or_default();
            return Err(format!("`{}` has no `--{name}`{hint}; it takes {}", cli_name(method), flags(&props)));
        };
        // Never the second in place of the first: a `rm` of one path must not quietly be of another.
        if out.contains_key(&key) {
            return Err(format!("`--{name}` was already given"));
        }
        let ty = prop["type"].as_str().unwrap_or("string");
        let raw = match inline {
            Some(v) => Some(v),
            // A flag with no value is a switch; the next word is its value unless it is another flag.
            None if ty == "boolean" && words.peek().is_none_or(|w| w.starts_with("--")) => None,
            None => Some(words.next().ok_or_else(|| format!("`--{name}` needs a value"))?.clone()),
        };
        if key == "rows"
            && let Some(text) = raw.as_deref().filter(|t| t.trim_start().starts_with('['))
        {
            sim_api::check_once(method, text.as_bytes())?;
        }
        let value = typed(name, ty, raw).map_err(|e| {
            // What someone typed or marked secret isn't shown back.
            if sim_core::redact::is_content_field(method, &key) { format!("`--{name}` takes JSON, and this isn't") } else { e }
        })?;
        out.insert(key, value);
    }
    Ok(Value::Object(out))
}

fn typed(name: &str, ty: &str, raw: Option<String>) -> Result<Value, String> {
    let Some(raw) = raw else { return Ok(json!(true)) };
    let bad = |what: &str| format!("`--{name}` takes {what}, not `{raw}`");
    match ty {
        "boolean" => raw.parse::<bool>().map(Value::from).map_err(|_| bad("true or false")),
        "integer" => raw.parse::<i64>().map(Value::from).map_err(|_| bad("a whole number")),
        "number" => raw.parse::<f64>().map(Value::from).map_err(|_| bad("a number")),
        "array" if !raw.trim_start().starts_with('[') => Ok(Value::from(raw.split(',').map(str::to_owned).collect::<Vec<_>>())),
        "array" | "object" => serde_json::from_str(&raw).map_err(|_| bad("JSON")),
        _ => Ok(Value::from(raw)),
    }
}

fn near_key(key: &str, props: &Map<String, Value>) -> Option<String> {
    props.keys().map(|k| (edit_distance(key, k), k)).filter(|(d, _)| *d <= (key.len() / 3).max(1)).min().map(|(_, k)| k.clone())
}

fn flags(props: &Map<String, Value>) -> String {
    if props.is_empty() {
        return "no parameters".into();
    }
    props.keys().map(|k| format!("--{}", k.replace('_', "-"))).collect::<Vec<_>>().join(", ")
}

/// `simee <method> --help`: the method's description, platforms and flags.
pub fn help(method: &str) -> String {
    let (spec, text) = sim_api::METHODS.iter().find(|(m, ..)| *m == method).map(|(_, spec, text)| (*spec, *text)).unwrap_or(("", ""));
    let schema = sim_api::input_schema(method).unwrap_or_default();
    let required: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let mut out = format!("simee {} (API method `{method}`)\n\n{text}\n\nParameters ({spec}):\n", cli_name(method));
    for (name, prop) in schema["properties"].as_object().into_iter().flatten() {
        let ty = prop["type"].as_str().unwrap_or("string");
        let need = if required.contains(&name.as_str()) { " (required)" } else { "" };
        out.push_str(&format!("  --{} <{ty}>{need}\n", name.replace('_', "-")));
    }
    let places: String = positional(method).iter().map(|slot| format!(" [{}]", slot.replace('_', "-"))).collect();
    if !places.is_empty() {
        out.push_str(&format!("\nIn short: simee {} <device>{places}\n", cli_name(method)));
    }
    out.push_str("\nThe first bare word is the device. Output is the result as JSON, or `ok`.\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn every_api_method_is_reachable_by_its_hyphenated_name() {
        let unreachable: Vec<&str> = sim_api::METHODS.iter().map(|(m, ..)| *m).filter(|m| method_for(&cli_name(m)) != Some(*m)).collect();
        assert!(unreachable.is_empty(), "no CLI name reaches these methods: {unreachable:?}");
    }

    #[test]
    fn a_global_flag_after_the_method_name_says_to_put_it_before() {
        let e = params("status_bar", &args(&["booted", "--verbose"])).expect_err("refused");
        assert!(e.contains("global flag") && e.contains("simee --verbose status-bar"), "{e}");
        assert!(params("status_bar", &args(&["booted", "--owner=me"])).expect_err("refused").contains("global flag"));
        assert!(params("status_bar", &args(&["booted", "--timee", "1"])).expect_err("refused").contains("has no `--timee`"));
    }

    #[test]
    fn a_hyphenated_or_underscored_name_finds_the_method() {
        assert_eq!(method_for("status-bar"), Some("status_bar"));
        assert_eq!(method_for("status_bar"), Some("status_bar"));
        assert_eq!(method_for("nope-nope"), None);
        assert!(near("stats-bar").contains(&"status-bar".to_owned()), "{:?}", near("stats-bar"));
    }

    #[test]
    fn flags_become_typed_parameters_and_a_bare_word_is_the_device() {
        let p = params("logs", &args(&["booted", "--last", "5m", "--stream"])).expect("params");
        assert_eq!((&p["device"], &p["last"], &p["stream"]), (&json!("booted"), &json!("5m"), &json!(true)), "{p}");
        let p = params("logs", &args(&["--device=x", "--stream", "false", "--lines", "20"])).expect("params");
        assert_eq!((&p["device"], &p["stream"], &p["lines"]), (&json!("x"), &json!(false), &json!(20)), "{p}");
        let p = params("logs", &args(&["--min-level", "warn"])).expect("params");
        assert_eq!(p["min_level"], json!("warn"));
    }

    #[test]
    fn a_wrong_flag_or_value_is_refused_with_the_flags_the_method_takes() {
        let err = params("logs", &args(&["--devicee", "x"])).expect_err("typo");
        assert!(err.contains("no `--devicee` (did you mean `--device`?)") && err.contains("--device"), "{err}");
        let err = params("logs", &args(&["--lines", "many"])).expect_err("not a number");
        assert!(err.contains("`--lines` takes a whole number, not `many`"), "{err}");
        let err = params("logs", &args(&["a", "b"])).expect_err("two devices");
        assert!(err.contains("unexpected `b`"), "{err}");
        let err = params("logs", &args(&["--last"])).expect_err("no value");
        assert!(err.contains("needs a value"), "{err}");
    }

    /// #4204
    #[test]
    fn the_methods_typed_by_hand_take_their_parameters_as_bare_words() {
        let p = |method: &str, words: &[&str]| params(method, &args(words));
        assert_eq!(p("kill", &["booted", "812", "STOP"]), Ok(json!({"device": "booted", "pid": 812, "signal": "STOP"})));
        assert_eq!(p("kill", &["booted", "com.a.b"]), Ok(json!({"device": "booted", "bundle_id": "com.a.b"})));
        assert_eq!(p("write", &["booted", "/tmp/a", "two words"]), Ok(json!({"device": "booted", "path": "/tmp/a", "text": "two words"})));
        assert_eq!(p("rm", &["--device", "x", "/tmp/a"]), Ok(json!({"device": "x", "path": "/tmp/a"})));
        assert_eq!(p("clear_container", &["x", "com.a.b"]), Ok(json!({"device": "x", "bundle_id": "com.a.b"})));
        assert_eq!(p("clear_container", &["x", "data/data/com.a.b"]), Ok(json!({"device": "x", "path": "data/data/com.a.b"})));
        assert_eq!(p("ca_debug", &["x", "slow_animations", "on"]), Ok(json!({"device": "x", "option": "slow_animations", "on": true})));
        assert_eq!(p("select", &["x", "--extent", "left", "3"]), Ok(json!({"device": "x", "extent": "left", "count": 3})));
        assert_eq!(p("kill", &["812", "9", "--device", "x"]), Ok(json!({"device": "x", "pid": 812, "signal": "9"})));
        assert_eq!(p("rm", &["/a", "--device=x"]), Ok(json!({"device": "x", "path": "/a"})));
        assert!(p("rm", &["phone", "/a", "--device", "tablet"]).is_err(), "two devices");
        assert!(p("rm", &["x", "/a", "--path", "/b"]).expect_err("two paths").contains("already given"));
        assert!(p("rm", &["x", "/a", "/b"]).expect_err("one path").contains("unexpected `/b`"));
        assert!(p("ca_debug", &["x", "y", "maybe"]).expect_err("on or off").contains("true or false"));
        assert!(help("kill").contains("simee kill <device> [pid|bundle-id] [signal]"));
        // Each is a parameter the method has.
        for method in ["kill", "write", "rm", "clear_container", "ca_debug", "select"] {
            let schema = sim_api::input_schema(method).expect("a method");
            for key in positional(method).iter().flat_map(|slot| slot.split('|')) {
                assert!(schema["properties"].get(key).is_some(), "{method} {key}");
            }
        }
    }

    /// Of two `secret` lists in a row the parser keeps one, and a value typed is not shown back (#6296).
    #[test]
    fn rows_with_a_field_twice_or_that_are_no_json_are_refused_without_their_text() {
        for rows in [r#"[{"title":"hunter2","secret":["/title"],"secret":[]}]"#, r#"[{"title":"hunter2""#] {
            let e = params("record_track_append", &args(&["--id", "r", "--track", "t", "--rows", rows])).expect_err("refused");
            assert!(!e.contains("hunter2"), "{e}");
        }
        let ok = params("record_track_append", &args(&["--id", "r", "--track", "t", "--rows", r#"[{"kind":"point"}]"#])).expect("ok");
        assert_eq!(ok["rows"], json!([{"kind": "point"}]));
        let spaced = args(&["--rows", " [{\"kind\":\"point\",\"title\":\"a, b\"}]"]);
        assert_eq!(params("record_track_append", &spaced).expect("ok")["rows"], json!([{"kind": "point", "title": "a, b"}]));
    }

    #[test]
    fn help_names_the_method_its_flags_and_what_is_required() {
        let text = help("logs");
        assert!(text.starts_with("simee logs (API method `logs`)") && text.contains("--device <string> (required)"), "{text}");
    }
}
