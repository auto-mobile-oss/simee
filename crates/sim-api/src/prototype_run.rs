//! `prototype_run` (#4061): a prototype spec run in the host with no emulator or simulator, by
//! `sim_prototype::runtime`: it is shown, given `steps` in order, and its last screen answered.
//! Nothing is kept between calls, and time is a clock that only the steps move. A step that needs
//! the screen drawn (`screenshot`, `tap` at a point) uses an installed Chromium (`view`).

use std::path::Path;

use serde_json::{Map, Value, json};
use sim_core::error_detail::coded;
use sim_prototype::events::EventFilter;
use sim_prototype::runtime::{Runtime, Snapshot};
use sim_prototype::simulate::ADVANCE_STEP_MS;
use sim_prototype::web_page::frame_ids;

use view::View;

mod view;

pub(crate) const METHODS: &[&str] = &["prototype_run"];

/// The most steps one call takes.
const MAX_STEPS: usize = 1000;
/// How far an `await_event` runs the clock when `within_ms` doesn't say.
const DEFAULT_WITHIN_MS: u64 = 5000;

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

#[derive(Debug, Clone)]
enum Step {
    Tap(String),
    /// A point of the screenshot.
    TapAt(u32, u32),
    /// Where to write the PNG; without it, it comes back in the answer.
    Screenshot(Option<String>),
    Type {
        node: String,
        text: String,
    },
    Patch(Value),
    Advance(u64),
    Await {
        filter: EventFilter,
        within_ms: u64,
    },
    Inspect,
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    let bad = |why: String| coded("bad_request", why);
    let spec = p
        .get("spec")
        .filter(|v| !v.is_null())
        .ok_or_else(|| bad("missing `spec`, a prototype spec (an object, JSON text or a file path)".into()))?;
    // Every step is read before the first one runs.
    let steps = parse(p.get("steps").filter(|v| !v.is_null())).map_err(bad)?;
    let frame = p.get("frame").and_then(Value::as_str);
    if let Some(wrong) = frame.filter(|f| !frame_ids().any(|id| id == *f)) {
        return Err(bad(format!("no device frame `{wrong}`; the frames are {}", frame_ids().collect::<Vec<_>>().join(", "))));
    }
    // A missing browser is said before anything runs.
    let mut view = if steps.iter().any(|(_, s)| matches!(s, Step::TapAt(..) | Step::Screenshot(_))) {
        let bin = crate::browser::find()
            .map_err(|why| coded("tool_missing", format!("a screenshot or a tap by coordinates needs a browser: {why}")))?;
        Some(View::new(bin, frame.map(str::to_owned)))
    } else {
        None
    };
    let spec = crate::prototype::load_spec(spec, false)?;
    let id = spec["id"].clone();
    let mut runtime = Runtime::show(spec).map_err(|e| coded("unsupported", e.to_string()))?;
    let mut done = Vec::new();
    let mut error = None;
    for (n, (name, step)) in steps.iter().enumerate() {
        let ran = run(&mut runtime, view.as_mut(), step);
        let mut row = json!({"step": name, "ok": ran.is_ok(), "clock_ms": runtime.inspect().clock_ms});
        match ran {
            Ok(more) => row.as_object_mut().into_iter().for_each(|r| r.extend(more.clone())),
            Err(why) => {
                error = Some(format!("step {} (`{name}`): {why}", n + 1));
                row["error"] = json!(why);
            }
        }
        done.push(row);
        if error.is_some() {
            break;
        }
    }
    let status = if error.is_some() { "step_failed" } else { "done" };
    let mut out = json!({"id": id, "status": status, "ok": error.is_none(), "steps": done, "screen": screen(&runtime.inspect())});
    if let Some(why) = error {
        out["error"] = json!(why);
    }
    if let Some(browser) = view.as_ref().and_then(View::browser) {
        out["browser"] = json!(browser);
    }
    Ok(out)
}

/// One step, and what its row says besides `ok`.
fn run(runtime: &mut Runtime, view: Option<&mut View>, step: &Step) -> Result<Map<String, Value>, String> {
    let mut more = Map::new();
    match step {
        Step::TapAt(x, y) => return view.ok_or("no browser")?.tap(runtime, *x, *y).map(|()| more),
        Step::Screenshot(path) => {
            let view::Shot { png, width, height, images_missing } = view.ok_or("no browser")?.screenshot(runtime)?;
            let params = path.as_ref().map_or_else(|| json!({}), |path| json!({"path": path}));
            let shot = crate::params::inline_bytes(|| crate::params::png_result(width, height, png, &params))?;
            more.insert("screenshot".into(), shot);
            if !images_missing.is_empty() {
                more.insert("images_missing".into(), json!(images_missing));
            }
            return Ok(more);
        }
        Step::Tap(node) => runtime.tap(node),
        Step::Type { node, text } => runtime.type_text(node, text),
        Step::Patch(ops) => runtime.patch(ops),
        Step::Advance(ms) => runtime.advance(*ms),
        Step::Inspect => {
            more.insert("screen".into(), screen(&runtime.inspect()));
            Ok(())
        }
        Step::Await { filter, within_ms } => {
            let event = runtime.await_event(filter, *within_ms).map_err(|e| e.to_string())?;
            let event = event.ok_or_else(|| format!("no such event within {within_ms} ms of the prototype's clock"))?;
            more.insert("event".into(), crate::prototype::event_json(&event));
            Ok(())
        }
    }
    .map_err(|e| e.to_string())?;
    Ok(more)
}

fn screen(s: &Snapshot) -> Value {
    let nodes: Vec<Value> = s
        .nodes
        .iter()
        .map(|n| {
            let mut node = json!({"type": n.kind});
            for (key, value) in [("id", &n.id), ("testTag", &n.test_tag), ("text", &n.text)] {
                if let Some(value) = value {
                    node[key] = json!(value);
                }
            }
            if n.conditional {
                node["conditional"] = json!(true);
            }
            node
        })
        .collect();
    json!({"shown": s.shown, "clock_ms": s.clock_ms, "state": s.state, "data": s.data, "stacks": s.stacks, "pages": s.pages, "nodes": nodes})
}

fn parse(steps: Option<&Value>) -> Result<Vec<(String, Step)>, String> {
    let Some(steps) = steps else { return Ok(Vec::new()) };
    let steps = steps.as_array().ok_or("`steps` is a list of objects, such as [{\"tap\": \"add\"}]")?;
    if steps.len() > MAX_STEPS {
        return Err(format!("`steps` has {}; at most {MAX_STEPS} run in one call", steps.len()));
    }
    steps.iter().enumerate().map(|(n, s)| step(s).map_err(|why| format!("step {}: {why}", n + 1))).collect()
}

fn step(value: &Value) -> Result<(String, Step), String> {
    const KINDS: &str = "a step is an object with one key: tap, type, patch, advance_ms, await_event, inspect or screenshot";
    let mut keys = value.as_object().ok_or(KINDS)?.iter();
    let (Some((name, arg)), None) = (keys.next(), keys.next()) else { return Err(KINDS.into()) };
    let ms = |v: &Value, key: &str| {
        v.as_u64()
            .filter(|ms| *ms <= ADVANCE_STEP_MS)
            .ok_or_else(|| format!("`{key}` is a whole number of milliseconds, at most {ADVANCE_STEP_MS}"))
    };
    let step = match name.as_str() {
        "tap" => match arg {
            Value::String(node) => Step::Tap(node.clone()),
            Value::Object(_) => {
                let fields = only(arg, name, &["x", "y"])?;
                let at = |key: &str| fields.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
                match (at("x"), at("y")) {
                    (Some(x), Some(y)) => Step::TapAt(x, y),
                    _ => return Err("`tap` at a point is {x, y}: whole pixels of the screenshot".into()),
                }
            }
            _ => return Err("`tap` is a node's id or testTag, or {x, y}".into()),
        },
        "screenshot" => match arg {
            Value::Bool(true) => Step::Screenshot(None),
            Value::String(path) if Path::new(path).is_absolute() => Step::Screenshot(Some(path.clone())),
            _ => return Err("`screenshot` is true, or the absolute path to write the PNG to".into()),
        },
        "type" => {
            let fields = only(arg, name, &["node", "text"])?;
            let text = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_owned);
            match (text("node"), text("text")) {
                (Some(node), Some(text)) => Step::Type { node, text },
                _ => return Err("`type` is {node, text}: a text field's id or testTag, and its new text".into()),
            }
        }
        "patch" if arg.is_array() => Step::Patch(arg.clone()),
        "patch" => return Err("`patch` is a list of ops, as `prototype` takes".into()),
        "advance_ms" => Step::Advance(ms(arg, name)?),
        "await_event" => {
            let fields = only(arg, name, &["name", "kind", "within_ms"])?;
            let text = |key: &str| match fields.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v.as_str().map(|s| Some(s.to_owned())).ok_or_else(|| format!("`{key}` is a string")),
            };
            let within_ms = match fields.get("within_ms") {
                None | Some(Value::Null) => DEFAULT_WITHIN_MS,
                Some(v) => ms(v, "within_ms")?,
            };
            Step::Await { filter: EventFilter { after_sequence: None, name: text("name")?, kind: text("kind")? }, within_ms }
        }
        "inspect" if *arg == json!(true) => Step::Inspect,
        "inspect" => return Err("`inspect` is true".into()),
        other => return Err(format!("no step `{other}`; {KINDS}")),
    };
    Ok((name.clone(), step))
}

/// `value` as an object with no key but `keys`.
fn only<'a>(value: &'a Value, step: &str, keys: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let fields = value.as_object().ok_or_else(|| format!("`{step}` is an object of {}", keys.join(", ")))?;
    match fields.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(other) => Err(format!("`{step}` has no `{other}`; it takes {}", keys.join(", "))),
        None => Ok(fields),
    }
}

#[cfg(test)]
#[path = "prototype_run_tests.rs"]
mod tests;
