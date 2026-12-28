//! Device media items (#4055): host files put on the device for a shown prototype, as `media` asks or as a
//! simulated `mediaLibrary.pick`, `camera.capture` or `audioRecorder.stop` names them, and an item's bytes read back. A file goes
//! there as any media upload does ([`mod@super::assets`]), then becomes an item of the prototype's. Neither a
//! file's name nor its bytes are logged.

use std::fs::File;
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Map, Value, json};
use sim_core::desktop_fetch::sha256_hex;
use sim_prototype::media_item::{ANY, MAX_ITEMS, MAX_TOTAL_BYTES, mime, paths};
use sim_prototype::media_upload::{HEAD_BYTES, Outgoing, signature_matches};

use super::assets::send_media;
use super::link::Link;
use super::{Action, Plan, State, patch, send};
use crate::params::{need_str, str_param};

/// What `media` is asked to do.
#[derive(Clone, Debug)]
pub(super) enum Ask {
    List,
    /// Reads an item, or its thumbnail, into a file on the host.
    Pull {
        item: String,
        path: PathBuf,
    },
    /// Puts files on the device, and what came of them at a `/data` pointer.
    Inject {
        files: Vec<HostFile>,
        into: Option<String>,
    },
    Remove {
        item: String,
    },
}

/// One host file, checked before the device is touched.
#[derive(Clone, Debug)]
pub(super) struct HostFile {
    path: PathBuf,
    mime: &'static str,
    size: u64,
    sha256: String,
}

/// The parameters of `media`.
pub(super) fn ask(p: &Value) -> Result<Ask, String> {
    let op = need_str(p, "op").map_err(|_| "prototype: `media` needs `op`: list, pull, inject or remove")?;
    let takes: &[&str] = match op {
        "list" => &[],
        "pull" => &["item", "path"],
        "inject" => &["files", "into"],
        "remove" => &["item"],
        _ => return Err(format!("prototype: unknown `op` `{op}` (list, pull, inject, remove)")),
    };
    if let Some(extra) =
        ["item", "path", "files", "into"].into_iter().find(|k| p.get(*k).is_some_and(|v| !v.is_null()) && !takes.contains(k))
    {
        return Err(format!("prototype: `op: {op}` takes no `{extra}`"));
    }
    let item = || {
        str_param(p, "item").map(str::to_owned).ok_or_else(|| format!("prototype: `op: {op}` needs `item`, an id that `op: list` gives"))
    };
    Ok(match op {
        "list" => Ask::List,
        "remove" => Ask::Remove { item: item()? },
        "pull" => {
            let path = str_param(p, "path").map(PathBuf::from).filter(|p| p.is_absolute() && p.file_name().is_some());
            Ask::Pull { item: item()?, path: path.ok_or("prototype: `op: pull` needs `path`, the absolute path of the file to write")? }
        }
        _ => {
            let files = p
                .get("files")
                .and_then(|v| paths(v, MAX_ITEMS))
                .ok_or_else(|| format!("prototype: `op: inject` needs `files`: 1 to {MAX_ITEMS} absolute paths to {ANY} files"))?;
            let into = str_param(p, "into").map(str::to_owned);
            if into.as_ref().is_some_and(|i| !i.starts_with("/data/")) {
                return Err("prototype: `into` is a pointer into the prototype's data, such as /data/photo".into());
            }
            Ask::Inject { files: read(&files)?, into }
        }
    })
}

/// The files at `paths`, each of the type its name says. They are read through for their checksums only.
pub(super) fn read(paths: &[String]) -> Result<Vec<HostFile>, String> {
    let mut out = Vec::new();
    for path in paths {
        let unreadable = |e: std::io::Error| format!("prototype: can't read {path}: {e}");
        let mime = mime(path).ok_or_else(|| format!("prototype: {path} is no picture, video or audio a device takes"))?;
        let mut file = File::open(path).map_err(unreadable)?;
        let about = file.metadata().map_err(unreadable)?;
        if !about.is_file() {
            return Err(format!("prototype: {path} isn't a regular file"));
        }
        let mut head = Vec::new();
        (&mut file).take(HEAD_BYTES as u64).read_to_end(&mut head).map_err(unreadable)?;
        file.rewind().map_err(unreadable)?;
        if about.len() > 0 && !signature_matches(mime, &head) {
            return Err(format!("prototype: {path}: the bytes aren't {mime}"));
        }
        // Its size against the limits, before a long read.
        Outgoing::begin_item("item", mime, about.len(), &"0".repeat(64)).map_err(|e| format!("prototype: {path}: {e}"))?;
        let sha256 = sha256_hex(&mut file).map_err(unreadable)?;
        out.push(HostFile { path: path.into(), mime, size: about.len(), sha256 });
    }
    if out.iter().map(|f| f.size).sum::<u64>() > MAX_TOTAL_BYTES {
        return Err(format!("prototype: a device holds {MAX_TOTAL_BYTES} bytes of media items at most"));
    }
    Ok(out)
}

/// Runs `media`.
pub(super) fn run(
    state: &mut State,
    device: &str,
    plan: Plan,
    connect: &mut impl FnMut() -> Result<Link, String>,
    now_ms: u64,
) -> Result<Value, String> {
    let id = plan.id.clone().ok_or("prototype: `media` needs `id`")?;
    match plan.media.clone().ok_or("prototype: `media` has nothing to do")? {
        Ask::List => Ok(json!({"id": id, "items": list(state, device, &id, connect)?})),
        Ask::Remove { item } => {
            if !list(state, device, &id, connect)?.iter().any(|i| i["asset"] == item.as_str()) {
                return Err(format!("prototype: \"{id}\" has no media item {item}"));
            }
            send(state, device, &mut *connect, "remove_prototype_media", json!({"id": id, "items": [item]}))?;
            Ok(json!({"id": id, "removed": [item]}))
        }
        Ask::Pull { item, path } => pull(state, device, &id, &item, &path, connect),
        Ask::Inject { files, into } => {
            let (items, how) = put(state, device, &id, &files, connect)?;
            let mut out = json!({"id": id, "items": items, "media_sent": how});
            if let Some(into) = into {
                // As a pick writes it: one item is the item itself.
                let value = if let [one] = items.as_slice() { one.clone() } else { json!(items) };
                let ops = json!([{"op": "add", "path": into, "value": value}]);
                let write = Plan { action: Action::Patch, ops: Some(ops), ..plan };
                match patch(state, device, write, &mut *connect, now_ms) {
                    Ok(landed) => {
                        out["into"] = json!(into);
                        out["revision"] = landed["revision"].clone();
                    }
                    Err(e) => {
                        remove(state, device, &id, &items, connect);
                        return Err(e);
                    }
                }
            }
            Ok(out)
        }
    }
}

/// Queues `files` as what the prototype's next `call` answers.
pub(super) fn answer_with(
    state: &mut State,
    device: &str,
    id: &str,
    call: &str,
    files: &[HostFile],
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<Value, String> {
    let (items, how) = put(state, device, id, files, connect)?;
    let ids: Vec<&Value> = items.iter().map(|i| &i["asset"]).collect();
    let fields = json!({"id": id, "call": call, "outcome": {"result": {"media": ids}}});
    if let Err(e) = send(state, device, &mut *connect, "queue_prototype_call_outcome", fields) {
        remove(state, device, id, &items, connect);
        return Err(e);
    }
    Ok(json!({"id": id, "queued": call, "simulated": true, "items": items, "media_sent": how}))
}

/// The items of `body`, a reply's.
fn items(body: &Map<String, Value>) -> Vec<Value> {
    body.get("mediaItems").and_then(Value::as_array).cloned().unwrap_or_default()
}

fn list(state: &mut State, device: &str, id: &str, connect: &mut impl FnMut() -> Result<Link, String>) -> Result<Vec<Value>, String> {
    send(state, device, connect, "list_prototype_media", json!({"id": id})).map(|body| items(&body))
}

/// Best effort: what is left goes with the prototype.
fn remove(state: &mut State, device: &str, id: &str, items: &[Value], connect: &mut impl FnMut() -> Result<Link, String>) {
    let ids: Vec<&Value> = items.iter().map(|i| &i["asset"]).collect();
    if !ids.is_empty() {
        let _ = send(state, device, connect, "remove_prototype_media", json!({"id": id, "items": ids}));
    }
}

/// Puts `files` on the device one after another, so it never holds two uploads, as items of `id`; all of
/// them or none. Returns the items and how the bytes went.
fn put(
    state: &mut State,
    device: &str,
    id: &str,
    files: &[HostFile],
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<(Vec<Value>, &'static str), String> {
    // A device that takes no items, or shows no such prototype, says so before a long upload.
    list(state, device, id, connect)?;
    let mut done: Vec<Value> = Vec::new();
    let mut how = "";
    for file in files {
        match put_one(state, device, id, file, connect) {
            Ok((item, sent)) => {
                done.push(item);
                how = sent;
            }
            Err(e) => {
                remove(state, device, id, &done, connect);
                return Err(format!("{e} (while sending {}; none of the files is on the device)", file.path.display()));
            }
        }
    }
    Ok((done, how))
}

fn put_one(
    state: &mut State,
    device: &str,
    id: &str,
    file: &HostFile,
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<(Value, &'static str), String> {
    let upload = format!("simee-item-{}", sim_core::entropy::hex(8).map_err(|e| format!("prototype: {e}"))?);
    let check = Outgoing::begin_item(&upload, file.mime, file.size, &file.sha256).map_err(|e| format!("prototype: {e}"))?;
    let begin = json!({"id": upload, "mimeType": file.mime, "size": file.size, "sha256": file.sha256, "item": true});
    let how = send_media(state, device, &file.path, check, begin, connect)?;
    let mut fields = json!({"id": id, "upload": upload});
    if let Some(name) = file.path.file_name().and_then(|n| n.to_str()) {
        fields["name"] = json!(name);
    }
    let body = send(state, device, connect, "put_prototype_media_item", fields)?;
    let item = items(&body).into_iter().next().filter(|i| i["asset"].is_string());
    item.map(|item| (item, how)).ok_or_else(|| "prototype: the device took the file but named no item".into())
}

/// The file an item is read into, deleted when this goes and it hasn't been renamed.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Reads an item's bytes into `path`. The file is there whole or not at all.
fn pull(
    state: &mut State,
    device: &str,
    id: &str,
    item: &str,
    path: &Path,
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<Value, String> {
    let unwritable = |e: std::io::Error| format!("prototype: can't write {}: {e}", path.display());
    let folder = path.parent().ok_or("prototype: `path` names no file")?;
    let part = Part(folder.join(format!(".simee-media-{}", sim_core::entropy::hex(8).map_err(unwritable)?)));
    let mut file = File::options().read(true).write(true).create_new(true).open(&part.0).map_err(unwritable)?;
    let (mut offset, mut size) = (0_u64, None);
    while size.is_none_or(|size| offset < size) {
        let body = send(state, device, &mut *connect, "read_prototype_media", json!({"id": id, "item": item, "offset": offset}))?;
        let odd = || "prototype: the device's answer isn't the item's next bytes".to_owned();
        let whole = body.get("mediaSize").and_then(Value::as_u64).ok_or_else(odd)?;
        let bytes = body.get("mediaData").and_then(Value::as_str);
        let bytes = bytes.and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok()).ok_or_else(odd)?;
        let end = offset + bytes.len() as u64;
        if size.is_some_and(|size| size != whole) || end > whole || (bytes.is_empty() && offset < whole) {
            return Err(odd());
        }
        file.write_all(&bytes).map_err(unwritable)?;
        (offset, size) = (end, Some(whole));
    }
    file.rewind().map_err(unwritable)?;
    let sha256 = sha256_hex(&mut file).map_err(unwritable)?;
    // Closed first: Windows renames no open file.
    drop(file);
    std::fs::rename(&part.0, path).map_err(unwritable)?;
    Ok(json!({"id": id, "item": item, "path": path, "bytes": offset, "sha256": sha256}))
}
