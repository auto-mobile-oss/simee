//! Files a client can fetch over the protocol (#4774): a result too big to send inline, kept as a
//! file and answered with a summary and a `resource_link`, and the host files a result names (an
//! exported recording, a crash report, a trace), which a client on another machine can't open. A
//! picture is kept too (#5507): the image block stays, and the structure says where to read it again.
//! Each is `simee://outputs/{id}`, read whole or in ranges for [`TTL`]. An id is given only to the
//! client whose call made it, and every read asks the policy again whether that call is allowed,
//! as a list's next page does ([`crate::tools::Pages`]).

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::backend::Backend;
use crate::rpc::RpcError;

pub const PREFIX: &str = "simee://outputs/";

/// How long an output can be read.
pub const TTL: Duration = Duration::from_secs(3600);

/// The most kept at once; the oldest go first.
const KEPT: usize = 256;

/// The most pictures written here kept at once: an agent takes one a step, each up to a few MB.
const PICTURES: usize = 64;

/// The most a read returns when it names no `length`, and at most.
const READ: u64 = 1 << 20;
const READ_MAX: u64 = 8 << 20;

/// The environment variable for the size in bytes past which a result is kept as a file: 64 KiB
/// unless set, as AutoMobile's; `0` sends every result inline.
pub const INLINE_MAX_ENV: &str = "SIMEE_MCP_INLINE_MAX_BYTES";
const INLINE_MAX: usize = 64 * 1024;

/// The most links one result carries.
const LINKS: usize = 20;

/// The longest text a kept result still says inline.
const RESIDUE_TEXT: usize = 1024;

fn inline_max() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| std::env::var(INLINE_MAX_ENV).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(INLINE_MAX))
}

/// The tools whose result names files simee wrote or found on the host, and the fields that do
/// (`None`: the result is a list of paths). A field that only repeats a path the client gave to
/// be read is not one of them.
const FILES: &[(&str, Option<&[&str]>)] = &[
    ("app_export", Some(&["path"])),
    ("audio_capture_stop", Some(&["path"])),
    ("audio_synthesize", Some(&["path"])),
    ("crash_app", Some(&["report"])),
    ("crash_reports", None),
    ("demo_render", Some(&["path"])),
    ("mem_artifact", Some(&["path"])),
    ("network_har", Some(&["path"])),
    ("perf_record", Some(&["path"])),
    ("plan_suite", Some(&["report"])),
    ("profile_vm", Some(&["raw", "folded", "trace"])),
    ("pull_file", Some(&["host_path"])),
    ("record_stop", Some(&["path"])),
    ("recording_export", Some(&["path"])),
    ("recording_frame", Some(&["path"])),
    ("scene_record", Some(&["path"])),
    ("screenshot", Some(&["path"])),
    ("screenshot_compare", Some(&["diff_path"])),
    ("signposts", Some(&["trace_file"])),
    ("wait_idle", Some(&["path"])),
];

/// The tools whose answer is a picture, and those whose answer is a frame that may have one.
const PICTURED: &[&str] = &["screenshot", "recording_frame", "thumbnail", "wait_idle", "scene_render"];
const FRAMES: &[&str] = &["observe", "watch"];

struct Kept {
    id: String,
    owner: String,
    tool: String,
    args: Value,
    at: Instant,
    path: PathBuf,
    mime: &'static str,
    /// Written here, so deleted here.
    ours: bool,
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The outputs of one server.
pub struct Outputs {
    dir: Option<PathBuf>,
    inline_max: usize,
    /// Where a call in a broker session leaves a file of this name ([`sim_api::session_output`]).
    session: fn(&Value, &str) -> Option<PathBuf>,
    kept: Mutex<VecDeque<Kept>>,
}

impl Default for Outputs {
    fn default() -> Outputs {
        Outputs::at(sim_core::state_dir::state_dir().map(|d| d.join("mcp-outputs")), inline_max())
    }
}

/// Whether `uri` is one of an [`Outputs`]' own, whether it is still kept or not.
pub fn is(uri: &str) -> bool {
    uri.starts_with(PREFIX)
}

/// The entry of `resources/templates/list`.
pub fn template() -> Value {
    json!({"uriTemplate": "simee://outputs/{id}{?offset,length}", "name": "output", "title": "Large result or host file",
        "description": "What a `resource_link` in a tool's result points to: a result too big to send inline (JSON), or a file simee \
                        wrote or found on its host, such as an exported recording or a crash report. Kept an hour, for the client \
                        that made the call. A read returns at most 1 MiB, or `length` bytes (8 MiB at most) from `offset`; \
                        `_meta` `simee/range` has the file's `size` and the `next_offset` to go on from (null at the end)."})
}

fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "json" | "ips" | "har" => "application/json",
        "txt" | "log" | "crash" | "yaml" | "yml" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn is_text(mime: &str) -> bool {
    mime.starts_with("text/") || mime == "application/json"
}

/// The size of the regular file at `path`: a link there is not followed.
fn file_size(path: &Path) -> Option<u64> {
    std::fs::symlink_metadata(path).ok().filter(std::fs::Metadata::is_file).map(|m| m.len())
}

impl Outputs {
    pub fn at(dir: Option<PathBuf>, inline_max: usize) -> Outputs {
        if let Some(dir) = &dir {
            sweep(dir);
        }
        Outputs { dir, inline_max, session: sim_api::session_output, kept: Mutex::default() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Kept>> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps a file and returns its `resource_link`.
    fn keep(&self, owner: &str, tool: &str, args: &Value, path: PathBuf, ours: bool, name: String) -> Option<Value> {
        let (id, mime, size) = (crate::tasks::new_id(), mime(&path), file_size(&path)?);
        let mut kept = self.lock();
        kept.retain(|k| k.at.elapsed() < TTL);
        while kept.len() >= KEPT {
            kept.pop_front();
        }
        let picture = |k: &Kept| k.ours && k.mime.starts_with("image/");
        if ours && mime.starts_with("image/") && kept.iter().filter(|k| picture(k)).count() >= PICTURES {
            let oldest = kept.iter().position(picture);
            oldest.and_then(|at| kept.remove(at));
        }
        let link = json!({"type": "resource_link", "uri": format!("{PREFIX}{id}"), "name": name, "mimeType": mime, "size": size});
        kept.push_back(Kept {
            id,
            owner: owner.to_owned(),
            tool: tool.to_owned(),
            args: args.clone(),
            at: Instant::now(),
            path,
            mime,
            ours,
        });
        Some(link)
    }

    /// Adds to a `CallToolResult` the links of the files it names, and keeps it as a file when its
    /// structure is over the inline limit: `schema` is what its `structuredContent` must still be.
    pub fn attach(&self, owner: &str, tool: &str, args: &Value, schema: &Value, result: &mut Value) {
        if result["isError"] == true {
            return;
        }
        let mut links: Vec<Value> = named_files(tool, &result["structuredContent"])
            .into_iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_string_lossy().into_owned();
                self.keep(owner, tool, args, path, false, name)
            })
            .collect();
        self.picture(owner, tool, args, &links, result);
        let images: Vec<Value> = result["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "image").cloned().collect();
        // A picture's own answer is small; a frame with one is as big as any frame.
        if (images.is_empty() || FRAMES.contains(&tool))
            && let Some((link, text, residue)) = self.spill(owner, tool, args, schema, &result["structuredContent"])
        {
            let text = json!({"type": "text", "text": text});
            result["content"] = std::iter::once(text).chain(images).collect();
            result["structuredContent"] = residue;
            links.insert(0, link);
        }
        if let Some(content) = result["content"].as_array_mut() {
            content.append(&mut links);
        }
    }

    /// Says in the structure of a result with a picture where to read the picture again: `uri`,
    /// `mime_type` and `bytes`, in its `screenshot` for a frame's. A picture that couldn't be written
    /// is in its block only.
    fn picture(&self, owner: &str, tool: &str, args: &Value, links: &[Value], result: &mut Value) {
        if !FRAMES.contains(&tool) && !PICTURED.contains(&tool) {
            return;
        }
        let blocks = result["content"].as_array();
        let Some(image) = blocks.into_iter().flatten().find(|b| b["type"] == "image") else { return };
        // A session kept the screenshot already: its file is linked.
        let link = links.iter().find(|l| l["mimeType"] == image["mimeType"]).cloned().or_else(|| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(image["data"].as_str()?).ok()?;
            let ext = if image["mimeType"] == "image/jpeg" { "jpg" } else { "png" };
            let (path, ours) = self.write(args, &format!("{tool}-{}.{ext}", crate::tasks::new_id()), &bytes)?;
            self.keep(owner, tool, args, path, ours, format!("{tool} image"))
        });
        let Some(link) = link else { return };
        amend(result, |shot| {
            let shot = if FRAMES.contains(&tool) { &mut shot["screenshot"] } else { shot };
            shot["uri"] = link["uri"].clone();
            shot["mime_type"] = link["mimeType"].clone();
            shot["bytes"] = link["size"].clone();
        });
    }

    /// Writes `bytes` as `name`: in the artifacts of the session `args` names, else here. Says
    /// whether the file is the server's to delete.
    fn write(&self, args: &Value, name: &str, bytes: &[u8]) -> Option<(PathBuf, bool)> {
        self.write_to((self.session)(args, name), name, bytes)
    }

    /// [`Outputs::write`], given where the call's session keeps `name`, if it is in one.
    fn write_to(&self, session: Option<PathBuf>, name: &str, bytes: &[u8]) -> Option<(PathBuf, bool)> {
        // A session's artifacts are its client's to keep and delete.
        let ours = session.is_none();
        let path = match session {
            Some(path) => path,
            None => self.dir.as_ref()?.join(name),
        };
        sim_core::private_file::write(&path, bytes)
            .map_err(|e| sim_core::serve_log::warn("sim_mcp", &format!("simee mcp: {e}; the result is only sent inline")))
            .ok()?;
        Some((path, ours))
    }

    /// The link and file of a result the server already keeps: `bytes`, from the same call by the
    /// same client. Nothing is written, and the file is kept an hour from now.
    fn again(&self, owner: &str, tool: &str, args: &Value, bytes: &[u8]) -> Option<(Value, PathBuf)> {
        let (id, path) = {
            let kept = self.lock();
            let same = |k: &&Kept| k.ours && k.mime == "application/json" && k.owner == owner && k.tool == tool && k.args == *args;
            let k = kept.iter().rev().filter(|k| k.at.elapsed() < TTL).find(same)?;
            (k.id.clone(), k.path.clone())
        };
        if file_size(&path)? != bytes.len() as u64 || std::fs::read(&path).ok()? != bytes {
            return None;
        }
        // Another server's `sweep` goes by this time.
        std::fs::File::options().write(true).open(&path).ok()?.set_modified(SystemTime::now()).ok()?;
        let mut kept = self.lock();
        let at = kept.iter().position(|k| k.id == id)?;
        let mut k = kept.remove(at)?;
        k.at = Instant::now();
        kept.push_back(k);
        let link = json!({"type": "resource_link", "uri": format!("{PREFIX}{id}"), "name": format!("{tool} result"),
            "mimeType": "application/json", "size": bytes.len()});
        Some((link, path))
    }

    /// The link, the text and the inline rest of a result over the limit. `None` leaves it inline:
    /// it fits, or it couldn't be written.
    fn spill(&self, owner: &str, tool: &str, args: &Value, schema: &Value, value: &Value) -> Option<(Value, String, Value)> {
        if self.inline_max == 0 || !crate::tools::exceeds(value, self.inline_max) {
            return None;
        }
        // A session's inline token goes in the reply, never in a file it didn't ask for.
        let json = if crate::scope::inline_token(value).is_some() {
            let mut kept = value.clone();
            kept["mcp"]["token"] = sim_core::redact::REDACTED.into();
            serde_json::to_vec(&kept)
        } else {
            serde_json::to_vec(value)
        }
        .ok()?;
        let name = format!("{tool}-{}.json", crate::tasks::new_id());
        let session = (self.session)(args, &name);
        // A static result such as `help`'s is large and the same every time: it is written once.
        let same = if session.is_none() { self.again(owner, tool, args, &json) } else { None };
        let (link, path, ours) = match same {
            Some((link, path)) => (link, path, true),
            None => {
                let (path, ours) = self.write_to(session, &name, &json)?;
                (self.keep(owner, tool, args, path.clone(), ours, format!("{tool} result"))?, path, ours)
            }
        };
        let uri = link["uri"].as_str()?;
        let text = format!(
            "The full result is {} bytes of JSON, kept {}: read the resource {uri} (add ?offset=…&length=… for a part), or on \
             this host the file {}. structuredContent holds it with its lists emptied and its long texts cut.",
            json.len(),
            if ours { "for an hour" } else { "in the session's artifacts" },
            path.display()
        );
        Some((link, text, residue(value, schema)))
    }

    /// `resources/read` of an output: the part of it `uri` asks for.
    pub fn read(&self, backend: &dyn Backend, owner: &str, uri: &str) -> Result<Value, RpcError> {
        let refused = |why: String| RpcError::invalid_params(why).with_data(json!({"uri": uri}));
        let (id, offset, length) = parse(uri).ok_or_else(|| {
            refused(format!("an output is `{PREFIX}{{id}}`, with `offset` and `length` (1 to {READ_MAX}) as whole numbers at most"))
        })?;
        let gone = || refused("This output has expired (they are kept an hour) or isn't one of yours: make the call again".to_owned());
        let (path, mime, tool, args) = {
            let kept = self.lock();
            let k = kept.iter().find(|k| k.id == id && k.owner == owner && k.at.elapsed() < TTL).ok_or_else(gone)?;
            (k.path.clone(), k.mime, k.tool.clone(), k.args.clone())
        };
        backend.permits(&tool, &args).map_err(refused)?;
        let size = file_size(&path).ok_or_else(gone)?;
        if offset > size {
            return Err(refused(format!("`offset` {offset} is past the end of the output ({size} bytes)")));
        }
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&path).and_then(|mut f| {
            f.seek(SeekFrom::Start(offset))?;
            f.take(length).read_to_end(&mut bytes)
        });
        read.map_err(|e| refused(format!("the output can't be read: {e}")))?;
        let mut content = json!({"uri": uri, "mimeType": mime});
        match if is_text(mime) { whole_characters(&bytes, offset + (bytes.len() as u64) < size) } else { None } {
            Some(text) => {
                bytes.truncate(text);
                content["text"] = String::from_utf8_lossy(&bytes).into();
            }
            None => content["blob"] = base64::engine::general_purpose::STANDARD.encode(&bytes).into(),
        }
        let end = offset + bytes.len() as u64;
        content["_meta"] = json!({"simee/range": {"offset": offset, "length": bytes.len(), "size": size,
            "next_offset": (end < size && !bytes.is_empty()).then_some(end)}});
        Ok(content)
    }
}

/// Changes a tool result's structure, and the text that says the same. Whether there is such a text: that
/// of a result kept elsewhere says where instead.
pub fn amend(result: &mut Value, change: impl FnOnce(&mut Value)) -> bool {
    let before = result["structuredContent"].to_string();
    change(&mut result["structuredContent"]);
    let after = result["structuredContent"].to_string();
    let text = result["content"].as_array_mut().into_iter().flatten().find(|b| b["text"] == before.as_str());
    let Some(text) = text else { return false };
    text["text"] = after.into();
    true
}

/// How many of `bytes` are whole characters, when they are text: `cut` ones may end inside one.
fn whole_characters(bytes: &[u8], cut: bool) -> Option<usize> {
    match std::str::from_utf8(bytes) {
        Ok(_) => Some(bytes.len()),
        Err(e) if cut && e.error_len().is_none() && e.valid_up_to() > 0 => Some(e.valid_up_to()),
        Err(_) => None,
    }
}

/// An output URI's id, offset and length.
fn parse(uri: &str) -> Option<(&str, u64, u64)> {
    let rest = uri.strip_prefix(PREFIX)?;
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (mut offset, mut length) = (None, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        let value = value.parse::<u64>().ok()?;
        match key {
            "offset" if offset.is_none() => offset = Some(value),
            "length" if length.is_none() && (1..=READ_MAX).contains(&value) => length = Some(value),
            _ => return None,
        }
    }
    (!id.is_empty()).then(|| (id, offset.unwrap_or(0), length.unwrap_or(READ)))
}

/// The host files `value`, a result of `tool`, names and that are there.
fn named_files(tool: &str, value: &Value) -> Vec<PathBuf> {
    let Some((_, fields)) = FILES.iter().find(|(t, _)| *t == tool) else { return Vec::new() };
    let named: Vec<&Value> = match fields {
        Some(fields) => fields.iter().filter_map(|f| value.get(*f)).collect(),
        // Before 2026-07-28 a list is under `result`.
        // `crash_reports {wait_ms}` has it under `reports`.
        None => {
            value.as_array().or_else(|| value["result"].as_array()).or_else(|| value["reports"].as_array()).into_iter().flatten().collect()
        }
    };
    let paths = named.into_iter().filter_map(Value::as_str).map(PathBuf::from);
    paths.filter(|p| p.is_absolute() && file_size(p).is_some()).take(LINKS).collect()
}

/// Deletes what servers that ended without cleaning up left in `dir`.
fn sweep(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age > TTL));
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `value` small enough to send: every list emptied, long texts cut and the fields `schema`
/// doesn't name left out, so what is left still is what the tool's output schema says.
fn residue(value: &Value, schema: &Value) -> Value {
    match value {
        Value::Array(_) => json!([]),
        Value::String(s) if s.len() > RESIDUE_TEXT => {
            let end = (0..=RESIDUE_TEXT).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
            format!("{}…", &s[..end]).into()
        }
        Value::Object(fields) => {
            let alts = schema["anyOf"].as_array().into_iter().flatten().chain([schema]);
            let properties: Vec<&Map<String, Value>> = alts.filter_map(|s| s["properties"].as_object()).collect();
            let kept = fields.iter().filter_map(|(k, v)| {
                let schema = properties.iter().find_map(|p| p.get(k))?;
                Some((k.clone(), residue(v, schema)))
            });
            Value::Object(kept.collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::rpc::Era;
    use crate::tools;
    use sim_core::scratch::Scratch;

    struct Policy(bool);

    impl Backend for Policy {
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> {
            Ok(Value::Null)
        }
        fn permits(&self, _: &str, _: &Value) -> Result<(), String> {
            if self.0 { Ok(()) } else { Err("not yours".into()) }
        }
    }

    fn shaped(outputs: &Outputs, tool: &str, value: Value) -> Value {
        let mut result = tools::result(tool, Ok(value), Era::Modern);
        outputs.attach("me", tool, &json!({}), &tools::output_schema(tool, Era::Modern), &mut result);
        result
    }

    #[test]
    fn a_big_result_in_a_session_goes_to_its_artifacts() {
        let (dir, art) = (Scratch::new("simee-outputs-own"), Scratch::new("simee-outputs-session"));
        let to: &'static Path = Box::leak(art.join("").into_boxed_path());
        static ART: OnceLock<&'static Path> = OnceLock::new();
        ART.get_or_init(|| to);
        let mut outputs = Outputs::at(Some(dir.join("")), 100);
        outputs.session = |p, name| (p["owner"] == "session:s1").then(|| ART.get().expect("set").join(name));
        let value = json!({"nodes": ["x".repeat(400)]});
        let run = |outputs: &Outputs, args: Value| {
            let mut result = tools::result("observe", Ok(value.clone()), Era::Modern);
            outputs.attach("me", "observe", &args, &tools::output_schema("observe", Era::Modern), &mut result);
            result["content"][0]["text"].as_str().expect("text").to_owned()
        };
        let text = run(&outputs, json!({"device": "a", "owner": "session:s1"}));
        assert!(text.contains(&art.join("").display().to_string()) && text.contains("in the session's artifacts"), "{text}");
        assert!(run(&outputs, json!({"device": "a"})).contains("kept for an hour"));
        drop(outputs);
        let left: Vec<_> = std::fs::read_dir(art.join("")).expect("dir").flatten().map(|f| f.path()).collect();
        assert_eq!(left.len(), 1, "the session keeps its file");
        assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&left[0]).expect("file")).expect("json"), value);
    }

    fn link(result: &Value) -> String {
        let blocks = result["content"].as_array().unwrap();
        blocks.iter().find(|b| b["type"] == "resource_link").unwrap()["uri"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_result_over_the_limit_is_a_summary_and_a_link_that_reads_back_whole() {
        let dir = Scratch::new("simee-outputs");
        let outputs = Outputs::at(Some(dir.join("o")), 2000);
        let small = json!([{"pid": 1, "name": "a"}]);
        assert_eq!(shaped(&outputs, "processes", small.clone())["structuredContent"], small, "a small one is as it was");

        let rows: Vec<Value> = (0..200).map(|i| json!({"pid": i, "name": "é".repeat(20)})).collect();
        let big = shaped(&outputs, "processes", json!(rows));
        assert_eq!(big["structuredContent"], json!([]));
        assert!(big.to_string().len() < 1500, "{big}");
        let uri = link(&big);
        let whole = outputs.read(&Policy(true), "me", &uri).unwrap();
        assert_eq!(serde_json::from_str::<Value>(whole["text"].as_str().unwrap()).unwrap(), json!(rows));
        assert_eq!(whole["_meta"]["simee/range"]["next_offset"], Value::Null);

        // In parts, none of which cuts a character.
        let (mut at, mut text) = (json!(0), String::new());
        while let Some(offset) = at.as_u64() {
            let part = outputs.read(&Policy(true), "me", &format!("{uri}?offset={offset}&length=333")).unwrap();
            text += part["text"].as_str().unwrap();
            at = part["_meta"]["simee/range"]["next_offset"].clone();
        }
        assert_eq!(text, whole["text"].as_str().unwrap());

        // It is one client's, while that client may make the call.
        assert!(outputs.read(&Policy(true), "you", &uri).unwrap_err().message.contains("expired"));
        assert!(outputs.read(&Policy(false), "me", &uri).unwrap_err().message.contains("not yours"));
        for bad in ["?offset=x", "?length=0", "?offset=1&offset=2", "?size=3"] {
            assert!(outputs.read(&Policy(true), "me", &format!("{uri}{bad}")).is_err(), "{bad}");
        }
        assert!(outputs.read(&Policy(true), "me", &format!("{uri}?offset=99999999")).unwrap_err().message.contains("past the end"));
        drop(outputs);
        assert_eq!(std::fs::read_dir(dir.join("o")).unwrap().count(), 0, "its files go with the server");
    }

    #[test]
    fn the_same_big_result_is_written_once() {
        let dir = Scratch::new("simee-outputs-again");
        let outputs = Outputs::at(Some(dir.join("o")), 100);
        let files = || std::fs::read_dir(dir.join("o")).unwrap().flatten().map(|f| f.path()).collect::<Vec<_>>();
        let rows = |name: &str| json!([{"pid": 1, "name": name.repeat(200)}]);
        let first = shaped(&outputs, "processes", rows("a"));
        let file = files()[0].clone();
        let hour_ago = SystemTime::now() - TTL;
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(hour_ago).unwrap();

        assert_eq!(shaped(&outputs, "processes", rows("a")), first, "the same answer, link and path");
        assert_eq!(files(), std::slice::from_ref(&file));
        assert!(std::fs::metadata(&file).unwrap().modified().unwrap() > hour_ago, "no other server sweeps it");

        // Another result, of the same size, and another client get files of their own.
        assert_ne!(link(&shaped(&outputs, "processes", rows("b"))), link(&first));
        let mut theirs = tools::result("processes", Ok(rows("b")), Era::Modern);
        outputs.attach("you", "processes", &json!({}), &tools::output_schema("processes", Era::Modern), &mut theirs);
        assert_eq!(files().len(), 3);

        // A file that was removed is written again.
        let again = shaped(&outputs, "processes", rows("c"));
        files().iter().for_each(|f| std::fs::remove_file(f).unwrap());
        let written = shaped(&outputs, "processes", rows("c"));
        assert_ne!(link(&written), link(&again));
        assert_eq!(files().len(), 1);
        assert!(outputs.read(&Policy(true), "me", &link(&written)).is_ok());
    }

    #[test]
    fn a_sessions_inline_token_stays_in_the_reply_and_out_of_the_kept_file() {
        let dir = Scratch::new("simee-outputs-token");
        let outputs = Outputs::at(Some(dir.join("o")), 100);
        let opened = json!({"session": "s", "requirement": {"platform": "android"}, "receipt": {"session": "s", "profile": "p".repeat(200)},
            "mcp": {"url": "http://127.0.0.1:1/mcp", "token": "f00d".repeat(16)}});
        let reply = shaped(&outputs, "session_open", opened.clone());
        assert_eq!(reply["structuredContent"]["mcp"], opened["mcp"], "{reply}");
        let kept = outputs.read(&Policy(true), "me", &link(&reply)).unwrap();
        assert!(kept["text"].as_str().is_some_and(|t| t.contains("[redacted]") && !t.contains("f00df00d")), "{kept}");
    }

    #[test]
    fn a_file_a_result_names_is_linked_and_one_it_only_repeats_is_not() {
        let dir = Scratch::new("simee-outputs-files");
        let outputs = Outputs::at(None, 0);
        let movie = dir.join("take.mp4");
        std::fs::write(&movie, [0, 159, 146, 150]).unwrap();
        let r = shaped(&outputs, "recording_export", json!({"id": "r", "path": movie, "bytes": 4}));
        let read = outputs.read(&Policy(true), "me", &link(&r)).unwrap();
        assert_eq!((&read["blob"], &read["mimeType"]), (&json!("AJ+Slg=="), &json!("video/mp4")));
        let reports = shaped(&outputs, "crash_reports", json!([movie, "/nowhere/x.ips"]));
        assert_eq!(reports["content"].as_array().unwrap().len(), 2, "the text and the one that is there: {reports}");
        let drained = shaped(&outputs, "crash_reports", json!({"reports": [movie], "pending": false, "unreported": []}));
        assert_eq!(drained["content"].as_array().unwrap().len(), 2, "{drained}");
        // A path the client gave to be read, a link and a failure name nothing.
        assert_eq!(shaped(&outputs, "mic_source", json!({"path": movie}))["content"].as_array().unwrap().len(), 1);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&movie, dir.join("l.mp4")).unwrap();
            let r = shaped(&outputs, "recording_export", json!({"path": dir.join("l.mp4")}));
            assert_eq!(r["content"].as_array().unwrap().len(), 1);
        }
        // A file that has gone says so.
        std::fs::remove_file(&movie).unwrap();
        assert!(outputs.read(&Policy(true), "me", &link(&r)).unwrap_err().message.contains("expired"));
    }

    #[test]
    fn a_picture_says_where_to_read_it_again() {
        let dir = Scratch::new("simee-outputs-picture");
        let outputs = Outputs::at(Some(dir.join("o")), 300);
        let shot = json!({"width": 2, "height": 1, "captured_ns": 7, "png": "AJ+Slg=="});
        let r = shaped(&outputs, "screenshot", shot.clone());
        let uri = r["structuredContent"]["uri"].as_str().unwrap();
        assert_eq!(
            r["structuredContent"],
            json!({"width": 2, "height": 1, "captured_ns": 7, "uri": uri, "mime_type": "image/png", "bytes": 4})
        );
        assert_eq!(r["content"][0]["data"], "AJ+Slg==", "the block stays");
        assert_eq!(serde_json::from_str::<Value>(r["content"][1]["text"].as_str().unwrap()).unwrap(), r["structuredContent"]);
        let read = outputs.read(&Policy(true), "me", uri).unwrap();
        assert_eq!((&read["blob"], &read["mimeType"]), (&json!("AJ+Slg=="), &json!("image/png")));

        // A frame's picture, with the frame over the inline limit.
        let frame = json!({"seq": 3, "windows": ["x".repeat(400)], "screenshot": shot});
        let r = shaped(&outputs, "observe", frame);
        let kept = &r["structuredContent"]["screenshot"];
        assert_eq!((&kept["bytes"], &kept["captured_ns"], kept.get("png")), (&json!(4), &json!(7), None), "{r}");
        assert!(outputs.read(&Policy(true), "me", kept["uri"].as_str().unwrap()).unwrap()["blob"] == "AJ+Slg==");
        assert_eq!(r["content"][1]["type"], "image", "{r}");
        let whole = outputs.read(&Policy(true), "me", &link(&r)).unwrap();
        assert!(whole["text"].as_str().unwrap().contains(kept["uri"].as_str().unwrap()), "{whole}");

        // Pictures push out pictures, not the frame kept before them.
        for _ in 0..PICTURES {
            shaped(&outputs, "thumbnail", json!({"width": 2, "png": "AJ+Slg=="}));
        }
        assert!(outputs.read(&Policy(true), "me", uri).is_err());
        assert!(outputs.read(&Policy(true), "me", &link(&r)).is_ok());
        // Nowhere to write: the block is all there is.
        let r = shaped(&Outputs::at(None, 0), "screenshot", json!({"width": 2, "height": 1, "png": "AJ+Slg=="}));
        assert_eq!(r["structuredContent"], json!({"width": 2, "height": 1}));
    }

    #[test]
    fn what_stays_inline_is_what_the_schema_says() {
        let schema = json!({"type": "object", "properties": {"n": {"type": "number"}, "rows": {"type": "array"}, "note": {"type": "string"},
            "in": {"type": "object", "properties": {"a": {"type": "array"}}}}, "required": ["n", "rows"]});
        let value = json!({"n": 1, "rows": [1, 2], "note": "é".repeat(2000), "in": {"a": [1], "b": 2}, "extra": 3});
        let left = residue(&value, &schema);
        assert_eq!((&left["n"], &left["rows"], &left["in"], left.get("extra")), (&json!(1), &json!([]), &json!({"a": []}), None));
        assert!(left["note"].as_str().unwrap().len() < RESIDUE_TEXT + 4);
        assert!(FILES.iter().all(|(t, _)| tools::is_tool(t)), "a tool in FILES was renamed");
    }
}
