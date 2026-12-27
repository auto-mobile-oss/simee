//! Device media items (#4055): the files a host may turn into one, what a simulated pick, capture or voice note names,
//! and the rule that a spec names no item itself. The device mints `media:` ids as it takes files, so one
//! written in a spec can only be stale or made up; `{data: "/pointer"}` on an image is how a spec shows one.

use serde_json::{Map, Value};
use std::path::Path;

use crate::asset::is_device_id;

/// The most items a device holds and a pick returns, and their bytes together.
pub const MAX_ITEMS: usize = 64;
pub const MAX_TOTAL_BYTES: u64 = 536_870_912;

/// What a device answers a refused item request with as `mediaCode`, beside an upload's own codes.
pub const REFUSALS: [&str; 3] = ["media_limit", "unknown_item", "unknown_prototype"];

/// The calls a host answers with files, and the most each takes.
pub fn most_files(call: &str) -> Option<usize> {
    match call {
        "mediaLibrary.pick" => Some(MAX_ITEMS),
        "camera.capture" | VOICE_NOTE => Some(1),
        _ => None,
    }
}

/// The call that hands over a voice note, the only one answered with audio.
const VOICE_NOTE: &str = "audioRecorder.stop";

/// The files `call` can be answered with, as a message names them.
fn takes(call: &str) -> &'static str {
    if call == VOICE_NOTE { AUDIO } else { PICTURES }
}

const PICTURES: &str = ".png, .jpg, .jpeg, .webp, .mp4 or .webm";
const AUDIO: &str = ".m4a, .mp3 or .ogg";
/// Every file an item can be made of.
pub const ANY: &str = ".png, .jpg, .jpeg, .webp, .mp4, .webm, .m4a, .mp3 or .ogg";

/// The media type the name of `path` gives it, for the types an item may have.
pub fn mime(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        _ => return None,
    })
}

/// The `files` of a simulated `call`'s result: `{files: [absolute paths]}` and nothing else.
pub fn result_files(call: &str, result: &Value) -> Result<Vec<String>, String> {
    let most = most_files(call).ok_or_else(|| format!("{call} takes no files"))?;
    let shape = || {
        let count = if most == 1 { "exactly one absolute path".to_owned() } else { format!("1 to {most} absolute paths") };
        // Nobody cancels a stop.
        let cancel = if call == VOICE_NOTE { "" } else { " To simulate a cancel, use {error: {code: \"cancelled\"}}." };
        format!("A {call} result is {{files: [...]}} with {count} to {} files.{cancel}", takes(call))
    };
    let files = result.as_object().filter(|r| r.len() == 1).and_then(|r| r.get("files")).ok_or_else(shape)?;
    let audio = |p: &String| mime(p).is_some_and(|m| m.starts_with("audio/"));
    paths(files, most).filter(|all| all.iter().all(|p| audio(p) == (call == VOICE_NOTE))).ok_or_else(shape)
}

/// 1 to `most` absolute paths of files an item can be made of.
pub fn paths(v: &Value, most: usize) -> Option<Vec<String>> {
    let list = v.as_array().filter(|l| (1..=most).contains(&l.len()))?;
    list.iter().map(|p| p.as_str().filter(|p| Path::new(p).is_absolute() && mime(p).is_some()).map(str::to_owned)).collect()
}

fn refusal(path: &str) -> String {
    format!(
        "{path}: a spec can't name a device media item: the device mints `media:` ids as it takes files. Bind the image to where the item is, {{\"data\": \"/pointer\"}}, and give the device a file with `simulate` or `media`"
    )
}

/// Why `spec` can't be shown: it names a device media item itself.
pub fn literal_in_spec(spec: &Value) -> Option<String> {
    spec.as_object().and_then(|fields| {
        fields.iter().find_map(|(key, value)| if key == "data" || key == "state" { held(value, key) } else { authored(value, key) })
    })
}

/// [`literal_in_spec`] for what the ops of a patch write.
pub fn literal_in_ops(ops: &Value) -> Option<String> {
    ops.as_array()?.iter().enumerate().find_map(|(i, op)| {
        let written = |key: &str| op.get(key).filter(|_| op["op"] != "test");
        let node = written("node").and_then(|v| authored(v, &format!("patch[{i}].node")));
        node.or_else(|| written("value").and_then(|v| held(v, &format!("patch[{i}].value"))))
    })
}

/// A value that is an item's id, or its thumbnail's: the whole string.
fn is_literal(text: &str) -> bool {
    text.strip_prefix("media:").is_some_and(|id| {
        let id = id.strip_suffix("/thumb").unwrap_or(id);
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// An id anywhere in `/data` or `/state`.
fn held(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::String(text) if is_literal(text) => Some(refusal(path)),
        Value::Array(all) => all.iter().enumerate().find_map(|(i, v)| held(v, &format!("{path}[{i}]"))),
        Value::Object(fields) => fields.iter().find_map(|(key, v)| held(v, &format!("{path}.{key}"))),
        _ => None,
    }
}

/// An id where a node names an asset. Text may say `media:` as it likes.
fn authored(value: &Value, path: &str) -> Option<String> {
    let names = |v: &Value| v.as_str().is_some_and(is_device_id);
    let named = |fields: &Map<String, Value>| {
        ["asset", "image"].into_iter().find(|key| {
            fields.get(*key).is_some_and(|v| {
                names(v) || v.as_object().is_some_and(|o| o.get("light").is_some_and(names) || o.get("dark").is_some_and(names))
            })
        })
    };
    match value {
        Value::Array(all) => all.iter().enumerate().find_map(|(i, v)| authored(v, &format!("{path}[{i}]"))),
        Value::Object(fields) => named(fields)
            .map(|key| refusal(&format!("{path}.{key}")))
            .or_else(|| fields.iter().find_map(|(key, v)| authored(v, &format!("{path}.{key}")))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_names_the_files_its_call_takes() {
        // An absolute path on every host: `/m/a.png` isn't one on Windows.
        let at = |name: &str| std::env::temp_dir().join(name).to_str().unwrap().to_owned();
        let many: Vec<String> = (0..65).map(|i| at(&format!("{i}.png"))).collect();
        for (call, result) in [
            ("mediaLibrary.pick", json!({"files": [at("a.PNG")]})),
            ("mediaLibrary.pick", json!({"files": many[..64]})),
            ("camera.capture", json!({"files": [at("clip.webm")]})),
            ("audioRecorder.stop", json!({"files": [at("note.m4a")]})),
            ("audioRecorder.stop", json!({"files": [at("note.MP3")]})),
            ("audioRecorder.stop", json!({"files": [at("note.ogg")]})),
        ] {
            assert_eq!(result_files(call, &result).unwrap().len(), result["files"].as_array().unwrap().len());
        }
        for (call, result, want) in [
            ("mediaLibrary.pick", json!({"files": []}), "1 to 64 absolute paths"),
            ("mediaLibrary.pick", json!({"files": many}), "1 to 64 absolute paths"),
            ("mediaLibrary.pick", json!({"files": ["a.png"]}), "absolute"),
            ("mediaLibrary.pick", json!({"files": [at("a.gif")]}), ".webm files"),
            ("mediaLibrary.pick", json!({"files": [at("a.png")], "extra": 1}), "is {files: [...]}"),
            ("mediaLibrary.pick", json!([at("a.png")]), "is {files: [...]}"),
            ("mediaLibrary.pick", json!({"media": ["media:1"]}), "is {files: [...]}"),
            ("camera.capture", json!({"files": [at("a.png"), at("b.png")]}), "exactly one absolute path"),
            ("mediaLibrary.pick", json!({"files": [at("note.m4a")]}), ".webm files"),
            ("camera.capture", json!({"files": [at("note.mp3")]}), ".webm files"),
        ] {
            let e = result_files(call, &result).unwrap_err();
            assert!(e.contains(want) && e.contains("cancelled"), "{e}");
        }
        for files in [json!([]), json!([at("clip.mp4")]), json!([at("a.m4a"), at("b.m4a")]), json!(["note.m4a"])] {
            let e = result_files("audioRecorder.stop", &json!({"files": files})).unwrap_err();
            assert!(e.ends_with("exactly one absolute path to .m4a, .mp3 or .ogg files."), "{e}");
        }
        assert_eq!(result_files("audioRecorder.start", &json!({})).unwrap_err(), "audioRecorder.start takes no files");
    }

    #[test]
    fn a_spec_that_names_an_item_is_told_where() {
        let bad = |spec: Value| literal_in_spec(&spec).unwrap();
        let image = json!({"root": {"type": "column", "children": [{"type": "image", "asset": "media:made-up"}]}});
        assert!(bad(image).starts_with("root.children[0].asset: a spec can't name"));
        assert!(bad(json!({"root": {"asset": {"light": "sun", "dark": "media:1"}}})).starts_with("root.asset"));
        assert!(bad(json!({"root": {"items": [{"image": "media:1/thumb"}]}})).starts_with("root.items[0].image"));
        assert!(bad(json!({"data": {"photos": [{"asset": "media:1-a"}]}})).starts_with("data.photos[0].asset"));
        assert!(bad(json!({"state": {"photo": "media:1/thumb"}})).starts_with("state.photo"));
        for fine in [
            json!({"root": {"type": "image", "asset": {"data": "/photo/asset"}}, "data": {"note": "media: the press"}}),
            json!({"root": {"type": "text", "text": "media:1"}, "state": {"url": "media:a/b.png"}}),
        ] {
            assert_eq!(literal_in_spec(&fine), None);
        }
    }

    #[test]
    fn so_is_a_patch_that_writes_one() {
        for op in [
            json!({"op": "add", "path": "/data/photo", "value": "media:1"}),
            json!({"op": "replaceNode", "id": "a", "node": {"type": "image", "asset": "media:1"}}),
        ] {
            assert!(literal_in_ops(&json!([{"op": "remove", "path": "/data/x"}, op])).unwrap().starts_with("patch[1]."));
        }
        assert_eq!(literal_in_ops(&json!([{"op": "test", "path": "/data/photo", "value": "media:1"}])), None);
    }
}
