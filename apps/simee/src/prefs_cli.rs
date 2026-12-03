//! `simee prefs` (#180): an app's preference stores over the `prefs_*` methods (docs/api.md).
//! With no flags it prints every key of the app's stores, or of one store, typed; `--stores` lists
//! the store ids; `--write key=value:type` and `--delete key` change one store (several in one
//! command go through `prefs_batch`, all or nothing); `--follow` prints the store as it is and
//! then each change as the app makes it, from the `prefs_watch` feed, until the feed ends.
//!
//! `--write`, not the issue's `--set`: `--set` is the global iOS device set flag, and clap allows
//! one meaning per name.

use std::io::Write;

use anyhow::{Result, bail};
use serde_json::{Value, json};

/// `simee prefs`'s arguments.
#[derive(clap::Args)]
pub struct PrefsArgs {
    /// A UDID, AVD name or `booted`.
    pub device: String,
    /// The app: its bundle id or package name.
    pub app: String,
    /// One store (an id `--stores` lists: Android `shared_prefs/<name>.xml` or
    /// `datastore/<name>.preferences_pb`, iOS the app's domain or an app-group suite); without
    /// it, every store of the app. Needed to write or delete.
    pub store: Option<String>,
    /// List the app's stores and their ids instead of reading them.
    #[arg(long, conflicts_with_all = ["store", "follow", "writes", "deletes"])]
    pub stores: bool,
    /// After printing the store(s), print each change as the app makes it (old -> new), until the
    /// feed ends (the device stops) or you press Ctrl+C.
    #[arg(long)]
    pub follow: bool,
    /// Set a key: `key=value:type`, type one of string, int, long, float, double, bool,
    /// string_set, date (ISO 8601), data (base64), array, dictionary. string_set, array and
    /// dictionary values are JSON (array and dictionary elements typed, {"type", "value"}).
    /// Repeat for several keys: they are written together, or none is.
    #[arg(long = "write", value_name = "KEY=VALUE:TYPE")]
    pub writes: Vec<String>,
    /// Remove a key. Repeat for several; with `--write`, all are one change.
    #[arg(long = "delete", value_name = "KEY")]
    pub deletes: Vec<String>,
    /// iOS: read through cfprefsd, for writes the app hasn't flushed to disk yet.
    #[arg(long)]
    pub fresh: bool,
    /// JSON: the method's answer as is; with `--follow`, one value per line (the read, then each change).
    #[arg(long)]
    pub json: bool,
}

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

/// The type names `prefs_write` takes.
const TYPES: [&str; 11] = ["string", "int", "long", "float", "double", "bool", "string_set", "date", "data", "array", "dictionary"];

/// How long one `prefs_watch` call waits for a change (the method's most is 60 s).
const FOLLOW_WAIT_MS: u64 = 30_000;

/// One `--write`: `key=value:type` as `prefs_batch`'s op `{key, type, value}`. The key ends at the
/// first `=` and the type starts after the last `:`, so a value may hold either.
pub fn parse_write(arg: &str) -> Result<Value> {
    let Some((key, rest)) = arg.split_once('=') else { bail!("`--write {arg}`: expected key=value:type") };
    if key.is_empty() {
        bail!("`--write {arg}`: the key is empty (key=value:type)");
    }
    let Some((text, ty)) = rest.rsplit_once(':').filter(|(_, ty)| TYPES.contains(ty)) else {
        bail!("`--write {arg}`: end it with the value's type, key=value:type, type one of {}", TYPES.join(", "));
    };
    let bad = |wants: &str| anyhow::anyhow!("`--write {arg}`: `{text}` isn't {wants} for type `{ty}`");
    let value = match ty {
        "string" | "date" | "data" => Value::String(text.to_owned()),
        "int" | "long" => Value::from(text.parse::<i64>().map_err(|_| bad("a whole number"))?),
        "float" | "double" => match text {
            "NaN" | "Infinity" | "-Infinity" => Value::String(text.to_owned()),
            _ => serde_json::from_str::<serde_json::Number>(text).map(Value::Number).map_err(|_| bad("a number"))?,
        },
        "bool" => Value::Bool(text.parse().map_err(|_| bad("true or false"))?),
        // string_set, array, dictionary
        _ => serde_json::from_str(text).map_err(|_| bad("JSON"))?,
    };
    Ok(json!({"key": key, "type": ty, "value": value}))
}

pub fn run(a: PrefsArgs, call: Call<'_>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let base = json!({"device": a.device, "bundle_id": a.app});
    let with = |extra: Value| {
        let mut p = base.clone();
        for (k, v) in extra.as_object().into_iter().flatten() {
            p[k] = v.clone();
        }
        p
    };
    if a.stores {
        let stores = call("prefs_stores", base.clone())?;
        if a.json {
            writeln!(out, "{}", serde_json::to_string_pretty(&stores)?)?;
        } else {
            write!(out, "{}", stores_text(&stores))?;
        }
        return Ok(());
    }
    let changing = !a.writes.is_empty() || !a.deletes.is_empty();
    if changing {
        let ops: Vec<Value> = a
            .writes
            .iter()
            .map(|w| parse_write(w))
            .chain(a.deletes.iter().map(|k| Ok(json!({"key": k, "delete": true}))))
            .collect::<Result<_>>()?;
        let Some(store) = a.store.as_deref() else {
            bail!("say which store to change: simee prefs {} {} <store> (`--stores` lists them)", a.device, a.app);
        };
        let done = match ops.as_slice() {
            [op] if op["delete"] == true => call("prefs_delete", with(json!({"store": store, "key": op["key"]})))?,
            [op] => call("prefs_write", with(json!({"store": store, "key": op["key"], "type": op["type"], "value": op["value"]})))?,
            _ => call("prefs_batch", with(json!({"store": store, "ops": ops})))?,
        };
        if a.json {
            writeln!(out, "{}", serde_json::to_string(&done)?)?;
        } else {
            writeln!(out, "{}", write_line(&done))?;
        }
        if !a.follow {
            return Ok(());
        }
    }
    let store = a.store.as_deref().map_or(json!({}), |s| json!({"store": s}));
    // The feed starts before the read, so a change in between is in the read or in the feed.
    let mut cursor = if a.follow { Some(feed_cursor(&call("prefs_watch", with(store.clone()))?)?) } else { None };
    if !changing {
        let mut read = with(store.clone());
        if a.fresh {
            read["fresh"] = true.into();
        }
        let values = call("prefs_read", read)?;
        if a.json && a.follow {
            // Following, every JSON value is one line, the read first.
            writeln!(out, "{}", serde_json::to_string(&values)?)?;
        } else if a.json {
            writeln!(out, "{}", serde_json::to_string_pretty(&values)?)?;
        } else {
            write!(out, "{}", read_text(&values, a.store.as_deref()))?;
        }
    }
    while let Some(at) = cursor.take() {
        out.flush()?;
        let mut poll = with(store.clone());
        poll["cursor"] = at.into();
        poll["wait_ms"] = FOLLOW_WAIT_MS.into();
        let polled = call("prefs_watch", poll)?;
        if polled["reset"] == true {
            writeln!(err, "simee prefs: the feed started again; changes since the last one may be missing (read the store again)")?;
        }
        if let Some(n) = polled["missed"].as_u64().filter(|n| *n > 0) {
            writeln!(err, "simee prefs: {n} change(s) were dropped before they were read")?;
        }
        for change in polled["events"].as_array().into_iter().flatten() {
            if a.json {
                writeln!(out, "{}", serde_json::to_string(change)?)?;
            } else {
                writeln!(out, "{}", change_line(change))?;
            }
        }
        if polled["ended"] == true {
            writeln!(err, "simee prefs: the feed ended (the device stopped)")?;
            break;
        }
        cursor = Some(feed_cursor(&polled)?);
    }
    Ok(())
}

fn feed_cursor(answer: &Value) -> Result<String> {
    match answer["cursor"].as_str() {
        Some(c) => Ok(c.to_owned()),
        None => bail!("`prefs_watch` answered no cursor: {answer}"),
    }
}

/// A typed value `{type, value}` as `value (type)`, the value as compact JSON.
fn typed(v: &Value) -> String {
    match (v.get("type").and_then(Value::as_str), v.get("value")) {
        (Some(ty), Some(value)) => format!("{value} ({ty})"),
        _ if v.is_null() => "(none)".to_owned(),
        _ => v.to_string(),
    }
}

/// One store's keys, one per line under its id.
fn store_lines(id: &str, values: &Value, text: &mut String) {
    use std::fmt::Write as _;
    let _ = writeln!(text, "{id}");
    match values.as_object() {
        Some(map) if map.is_empty() => text.push_str("  (no keys)\n"),
        Some(map) => {
            let width = map.keys().map(|k| k.chars().count()).max().unwrap_or(0);
            for (key, v) in map {
                let _ = writeln!(text, "  {key:width$}  {}", typed(v));
            }
        }
        None => {
            let _ = writeln!(text, "  {values}");
        }
    }
}

/// `prefs_read`'s answer: each store read, `[{store, values} | {store, error}]` (one store is a
/// list of one).
pub fn read_text(answer: &Value, store: Option<&str>) -> String {
    let mut text = String::new();
    let one = |s: &Value, text: &mut String| {
        // `store` is the store's description ({id, kind, ...}); an id alone reads the same.
        let id = s["store"]["id"].as_str().or(s["store"].as_str()).or(store).unwrap_or("store");
        match s.get("error").and_then(Value::as_str) {
            Some(e) => text.push_str(&format!("{id}\n  error: {e}\n")),
            None => store_lines(id, s.get("values").unwrap_or(s), text),
        }
    };
    match answer {
        Value::Array(stores) if stores.is_empty() => text.push_str("no preference stores\n"),
        Value::Array(stores) => stores.iter().for_each(|s| one(s, &mut text)),
        other => one(other, &mut text),
    }
    text
}

/// `prefs_stores`' answer: each store's id and kind.
pub fn stores_text(answer: &Value) -> String {
    let rows: Vec<&Value> = answer.as_array().map(|a| a.iter().collect()).unwrap_or_default();
    if rows.is_empty() {
        return "no preference stores\n".to_owned();
    }
    let width = rows.iter().filter_map(|s| s["id"].as_str()).map(|id| id.chars().count()).max().unwrap_or(0);
    rows.iter().map(|s| format!("{:width$}  {}\n", s["id"].as_str().unwrap_or("?"), s["kind"].as_str().unwrap_or(""))).collect()
}

/// A write's answer: what changed, when the app sees it and what was done to the app.
pub fn write_line(done: &Value) -> String {
    let keys = match (done.get("key"), done.get("keys")) {
        (Some(Value::String(k)), _) => k.clone(),
        (_, Some(Value::Array(ks))) => ks.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        _ => "?".to_owned(),
    };
    let visible = match done["visible"].as_str() {
        Some("now") => "the app sees it now".to_owned(),
        Some("after_relaunch") => "the app sees it after a relaunch".to_owned(),
        Some(other) => format!("visible: {other}"),
        None => String::new(),
    };
    let mut line = format!("{}: {keys}", done["store"].as_str().unwrap_or("store"));
    if !visible.is_empty() {
        line.push_str(&format!("; {visible}"));
    }
    match done["app"].as_str() {
        Some("untouched") | None => {}
        Some(app) => line.push_str(&format!(" (app {app})")),
    }
    if let Some(note) = done["note"].as_str() {
        line.push_str(&format!(": {note}"));
    }
    line
}

/// One change from the feed: `<at> <store> <key>: <old> -> <new>`.
pub fn change_line(c: &Value) -> String {
    format!(
        "{} {} {}: {} -> {}",
        c["at"].as_str().unwrap_or("-"),
        c["store"].as_str().unwrap_or("?"),
        c["key"].as_str().unwrap_or("?"),
        typed(&c["old"]),
        typed(&c["new"])
    )
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A scripted API: answers in order per call, records each call.
    struct Script {
        answers: VecDeque<(&'static str, Value)>,
        calls: Vec<(String, Value)>,
    }

    impl Script {
        fn new(answers: Vec<(&'static str, Value)>) -> Script {
            Script { answers: answers.into(), calls: Vec::new() }
        }

        fn run(&mut self, args: &[&str]) -> Result<(String, String)> {
            let a = parse(args);
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut call = |method: &str, params: Value| -> Result<Value> {
                self.calls.push((method.to_owned(), params));
                match self.answers.pop_front() {
                    Some((m, answer)) if m == method => Ok(answer),
                    Some((m, _)) => bail!("expected a {m} call, got {method}"),
                    None => bail!("no answer scripted for {method}"),
                }
            };
            run(a, &mut call, &mut out, &mut err)?;
            Ok((String::from_utf8(out)?, String::from_utf8(err)?))
        }

        fn methods(&self) -> Vec<&str> {
            self.calls.iter().map(|(m, _)| m.as_str()).collect()
        }
    }

    #[derive(clap::Parser)]
    struct Wrap {
        #[command(flatten)]
        args: PrefsArgs,
    }

    fn parse(args: &[&str]) -> PrefsArgs {
        use clap::Parser as _;
        Wrap::try_parse_from(std::iter::once("prefs").chain(args.iter().copied())).expect("arguments").args
    }

    #[test]
    fn a_write_is_key_equals_value_colon_type() {
        assert_eq!(parse_write("theme=dark:string").expect("string"), json!({"key": "theme", "type": "string", "value": "dark"}));
        // The key ends at the first `=`, the type starts after the last `:`.
        assert_eq!(parse_write("url=http://a?b=c:string").expect("url")["value"], "http://a?b=c");
        assert_eq!(parse_write("n=-42:int").expect("int")["value"], -42);
        assert_eq!(parse_write("big=9007199254740993:long").expect("long")["value"], 9007199254740993_i64);
        assert_eq!(parse_write("f=0.1:float").expect("float")["value"], json!(0.1));
        assert_eq!(parse_write("f=NaN:double").expect("nan")["value"], "NaN");
        assert_eq!(parse_write("on=true:bool").expect("bool")["value"], true);
        assert_eq!(parse_write("tags=[\"a\",\"b\"]:string_set").expect("set")["value"], json!(["a", "b"]));
        assert_eq!(
            parse_write("d={\"x\":{\"type\":\"int\",\"value\":1}}:dictionary").expect("dict")["value"],
            json!({"x": {"type": "int", "value": 1}})
        );
        assert_eq!(parse_write("when=2026-01-02T03:04:05Z:date").expect("date")["value"], "2026-01-02T03:04:05Z");
        assert_eq!(parse_write("empty=:string").expect("empty")["value"], "");
        for (bad, says) in [
            ("theme", "key=value:type"),
            ("=x:string", "the key is empty"),
            ("theme=dark", "end it with the value's type"),
            ("url=http://a", "end it with the value's type"),
            ("n=1.5:int", "isn't a whole number"),
            ("f=fast:double", "isn't a number"),
            ("on=yes:bool", "isn't true or false"),
            ("tags=a,b:string_set", "isn't JSON"),
        ] {
            let e = parse_write(bad).expect_err(bad).to_string();
            assert!(e.contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn a_read_prints_each_store_and_its_typed_keys() {
        let mut s = Script::new(vec![(
            "prefs_read",
            json!([
                {"store": {"id": "shared_prefs/settings.xml", "kind": "shared_prefs"}, "values": {"theme": {"type": "string", "value": "dark"}, "launches": {"type": "int", "value": 3}}},
                {"store": {"id": "datastore/user.preferences_pb", "kind": "datastore"}, "values": {}},
                {"store": {"id": "shared_prefs/broken.xml", "kind": "shared_prefs"}, "error": "not XML"},
            ]),
        )]);
        let (out, _) = s.run(&["pixel", "com.example.app"]).expect("read");
        assert_eq!(
            out,
            "shared_prefs/settings.xml\n  launches  3 (int)\n  theme     \"dark\" (string)\n\
             datastore/user.preferences_pb\n  (no keys)\nshared_prefs/broken.xml\n  error: not XML\n"
        );
        assert_eq!(s.calls[0].1, json!({"device": "pixel", "bundle_id": "com.example.app"}));
    }

    #[test]
    fn a_read_of_one_store_passes_it_and_fresh() {
        let mut s = Script::new(vec![(
            "prefs_read",
            json!([{"store": {"id": "com.example.app", "kind": "defaults"}, "values": {"on": {"type": "bool", "value": true}}}]),
        )]);
        let (out, _) = s.run(&["booted", "com.example.app", "com.example.app", "--fresh"]).expect("read");
        assert_eq!(out, "com.example.app\n  on  true (bool)\n");
        assert_eq!(s.calls[0].1, json!({"device": "booted", "bundle_id": "com.example.app", "store": "com.example.app", "fresh": true}));
        // --json prints the answer as it is.
        let answer = json!([{"store": {"id": "s"}, "values": {}}]);
        let mut s = Script::new(vec![("prefs_read", answer.clone())]);
        let (out, _) = s.run(&["booted", "a", "s", "--json"]).expect("json");
        assert_eq!(serde_json::from_str::<Value>(&out).expect("json"), answer);
    }

    #[test]
    fn stores_lists_ids_and_kinds() {
        let mut s = Script::new(vec![(
            "prefs_stores",
            json!([{"id": "shared_prefs/settings.xml", "kind": "shared_prefs"}, {"id": "datastore/a.preferences_pb", "kind": "datastore"}]),
        )]);
        let (out, _) = s.run(&["pixel", "com.example.app", "--stores"]).expect("stores");
        assert_eq!(out, "shared_prefs/settings.xml   shared_prefs\ndatastore/a.preferences_pb  datastore\n");
        assert_eq!(stores_text(&json!([])), "no preference stores\n");
    }

    #[test]
    fn one_write_or_delete_is_its_own_method_and_several_are_one_batch() {
        let mut s = Script::new(vec![(
            "prefs_write",
            json!({"store": "shared_prefs/s.xml", "key": "theme", "visible": "after_relaunch", "app": "stopped", "note": "the app was running"}),
        )]);
        let (out, _) = s.run(&["pixel", "a.b", "shared_prefs/s.xml", "--write", "theme=dark:string"]).expect("write");
        assert_eq!(out, "shared_prefs/s.xml: theme; the app sees it after a relaunch (app stopped): the app was running\n");
        assert_eq!(
            s.calls[0].1,
            json!({"device": "pixel", "bundle_id": "a.b", "store": "shared_prefs/s.xml", "key": "theme", "type": "string", "value": "dark"})
        );

        let mut s = Script::new(vec![("prefs_delete", json!({"store": "d", "key": "k", "visible": "now", "app": "untouched"}))]);
        let (out, _) = s.run(&["phone", "a.b", "d", "--delete", "k"]).expect("delete");
        assert_eq!(out, "d: k; the app sees it now\n");
        assert_eq!(s.calls[0].1, json!({"device": "phone", "bundle_id": "a.b", "store": "d", "key": "k"}));

        let mut s = Script::new(vec![("prefs_batch", json!({"store": "d", "keys": ["a", "b"], "visible": "now", "app": "untouched"}))]);
        let (out, _) = s.run(&["phone", "a.b", "d", "--write", "a=1:int", "--delete", "b"]).expect("batch");
        assert_eq!(out, "d: a, b; the app sees it now\n");
        assert_eq!(s.calls[0].1["ops"], json!([{"key": "a", "type": "int", "value": 1}, {"key": "b", "delete": true}]));
    }

    #[test]
    fn a_change_needs_a_store_and_a_bad_write_calls_nothing() {
        let mut s = Script::new(vec![]);
        let e = s.run(&["phone", "a.b", "--delete", "k"]).expect_err("no store").to_string();
        assert!(e.contains("say which store") && e.contains("--stores"), "{e}");
        let e = s.run(&["phone", "a.b", "s", "--write", "k=v"]).expect_err("no type").to_string();
        assert!(e.contains("type"), "{e}");
        assert!(s.calls.is_empty());
    }

    #[test]
    fn follow_starts_the_feed_before_the_read_and_prints_each_change_until_it_ends() {
        let change = json!({"store": "s", "key": "theme", "old": {"type": "string", "value": "light"}, "new": {"type": "string", "value": "dark"}, "at": "2026-12-03T10:00:00Z"});
        let added = json!({"store": "s", "key": "n", "old": null, "new": {"type": "int", "value": 1}, "at": "2026-12-03T10:00:01Z"});
        let mut s = Script::new(vec![
            ("prefs_watch", json!({"cursor": "1:0", "events": []})),
            ("prefs_read", json!([{"store": {"id": "s"}, "values": {"theme": {"type": "string", "value": "light"}}}])),
            ("prefs_watch", json!({"cursor": "1:1", "events": [change]})),
            ("prefs_watch", json!({"cursor": "1:1", "events": []})),
            ("prefs_watch", json!({"cursor": "2:0", "events": [], "reset": true})),
            ("prefs_watch", json!({"cursor": "2:3", "events": [added], "missed": 2})),
            ("prefs_watch", json!({"cursor": "2:3", "events": [], "ended": true})),
        ]);
        let (out, err) = s.run(&["phone", "a.b", "s", "--follow"]).expect("follow");
        assert_eq!(
            out,
            "s\n  theme  \"light\" (string)\n\
             2026-12-03T10:00:00Z s theme: \"light\" (string) -> \"dark\" (string)\n\
             2026-12-03T10:00:01Z s n: (none) -> 1 (int)\n"
        );
        assert!(err.contains("started again") && err.contains("2 change(s) were dropped") && err.contains("feed ended"), "{err}");
        assert_eq!(s.methods()[..2], ["prefs_watch", "prefs_read"]);
        assert_eq!(s.calls[0].1, json!({"device": "phone", "bundle_id": "a.b", "store": "s"}));
        let polls: Vec<&Value> = s.calls.iter().filter(|(m, _)| m == "prefs_watch").map(|(_, p)| p).skip(1).collect();
        let cursors: Vec<&str> = polls.iter().filter_map(|p| p["cursor"].as_str()).collect();
        assert_eq!(cursors, ["1:0", "1:1", "1:1", "2:0", "2:3"]);
        assert!(polls.iter().all(|p| p["wait_ms"] == FOLLOW_WAIT_MS && p["store"] == "s"), "{polls:?}");
    }

    #[test]
    fn follow_after_a_write_skips_the_read_and_json_prints_a_change_per_line() {
        let change = json!({"store": "s", "key": "k", "old": null, "new": {"type": "bool", "value": true}, "at": "t"});
        let mut s = Script::new(vec![
            ("prefs_write", json!({"store": "s", "key": "k", "visible": "now", "app": "untouched"})),
            ("prefs_watch", json!({"cursor": "1:0", "events": []})),
            ("prefs_watch", json!({"cursor": "1:1", "events": [change], "ended": true})),
        ]);
        let (out, _) = s.run(&["phone", "a.b", "s", "--write", "k=true:bool", "--follow", "--json"]).expect("follow");
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1], change);
        assert_eq!(s.methods(), ["prefs_write", "prefs_watch", "prefs_watch"]);
    }

    #[test]
    fn follow_json_prints_the_read_on_one_line_before_the_changes() {
        let read = json!([{"store": {"id": "s"}, "values": {"theme": {"type": "string", "value": "light"}}}]);
        let change = json!({"store": "s", "key": "theme", "old": null, "new": {"type": "string", "value": "dark"}, "at": "t"});
        let mut s = Script::new(vec![
            ("prefs_watch", json!({"cursor": "1:0", "events": []})),
            ("prefs_read", read.clone()),
            ("prefs_watch", json!({"cursor": "1:1", "events": [change], "ended": true})),
        ]);
        let (out, _) = s.run(&["phone", "a.b", "s", "--follow", "--json"]).expect("follow");
        let lines: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).expect("a JSON line")).collect();
        assert_eq!(lines, [read.clone(), change]);
        // Without --follow the read is one value, pretty-printed as before.
        let mut s = Script::new(vec![("prefs_read", read.clone())]);
        let (out, _) = s.run(&["phone", "a.b", "s", "--json"]).expect("read");
        assert_eq!(out, format!("{}\n", serde_json::to_string_pretty(&read).expect("json")));
    }

    #[test]
    fn follow_with_every_store_names_none() {
        let mut s = Script::new(vec![
            ("prefs_watch", json!({"cursor": "1:0", "events": []})),
            ("prefs_read", json!([])),
            ("prefs_watch", json!({"cursor": "1:0", "events": [], "ended": true})),
        ]);
        let (out, _) = s.run(&["phone", "a.b", "--follow"]).expect("follow");
        assert_eq!(out, "no preference stores\n");
        assert!(s.calls.iter().all(|(_, p)| p.get("store").is_none()), "{:?}", s.calls);
    }

    #[test]
    fn write_is_not_the_global_device_set_flag() {
        use clap::Parser as _;
        let cli = crate::Cli::try_parse_from(["simee", "--set", "/sims", "prefs", "booted", "a.b", "a.b", "--write", "k=1:int"])
            .expect("arguments");
        assert_eq!(cli.set.as_deref(), Some("/sims"));
        let crate::Cmd::Prefs(a) = cli.command else { panic!("not prefs") };
        assert_eq!((a.store.as_deref(), a.writes), (Some("a.b"), vec!["k=1:int".to_owned()]));
    }

    #[test]
    fn stores_conflicts_with_reading_or_changing_one() {
        use clap::Parser as _;
        for args in [&["d", "a", "s", "--stores"][..], &["d", "a", "--stores", "--follow"], &["d", "a", "--stores", "--delete", "k"]] {
            assert!(Wrap::try_parse_from(std::iter::once("prefs").chain(args.iter().copied())).is_err(), "{args:?}");
        }
    }
}
