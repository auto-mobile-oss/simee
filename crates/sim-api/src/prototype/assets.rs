//! The files a spec names (`assets` on `show` and `save`, #2530), sent before it: images, fonts and shaders
//! whole in one message, media in checked chunks (#4053). A media file is read twice, once for its checksum
//! and once to send it, a chunk at a time, so neither side holds more of it than that. To an app on a
//! simulator its bytes go through the app's container instead of the socket, and the agent checks them there.

use std::fs::File;
use std::io::{Read, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Value, json};
use sim_core::error_detail::coded;
use sim_core::prototype_agent::LEFT_FILE;
use sim_prototype::asset::{CHUNK_BYTES, Kind, MAX_FILES, MAX_TOTAL_BYTES, check, check_sized, kind};
use sim_prototype::media_upload::{self as media, Outgoing};
use sim_prototype::web_page::MAX_PAGE_BYTES;

use super::link::Link;
use super::{State, send};

/// One file for the device, checked.
#[derive(Clone, Debug)]
pub(super) struct Asset {
    pub(super) id: String,
    pub(super) kind: Kind,
    content: Content,
}

#[derive(Clone, Debug)]
enum Content {
    /// Read: it goes in one message.
    Whole(Vec<u8>),
    /// Left on disk until it is sent.
    Media { path: PathBuf, size: u64, sha256: String },
}

/// What [`upload`] put on the device.
#[derive(Debug, Default)]
pub(super) struct Uploaded {
    pub(super) ids: Vec<String>,
    /// How the media files went: `chunks`, or `file` through the app's container.
    media_sent: Option<&'static str>,
}

impl Uploaded {
    /// Adds how media was sent to a call's result, when any was.
    pub(super) fn note(&self, out: &mut Value) {
        if let Some(how) = self.media_sent {
            out["media_sent"] = json!(how);
        }
    }
}

/// The files of `assets`, `[{id, path}]`, checked against AutoMobile's limits.
pub(super) fn assets(v: Option<&Value>) -> Result<Vec<Asset>, String> {
    const SHAPE: &str = "prototype: `assets` is an array of {id, path}, each path absolute";
    let list = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(v) => v.as_array().ok_or(SHAPE)?,
    };
    if list.len() > MAX_FILES {
        return Err(format!("prototype: `assets` takes at most {MAX_FILES} files"));
    }
    let mut out: Vec<Asset> = Vec::new();
    for item in list {
        let text = |key: &str| item.get(key).and_then(Value::as_str);
        let (id, path) = text("id").zip(text("path")).filter(|(_, p)| Path::new(p).is_absolute()).ok_or(SHAPE)?;
        if out.iter().any(|a| a.id == id) {
            return Err(format!("prototype: `assets` names `{id}` twice"));
        }
        out.push(read(id, path)?);
    }
    let (mut whole, mut streamed, mut count) = (0_usize, 0_u64, 0_usize);
    for asset in &out {
        match &asset.content {
            Content::Whole(bytes) => whole += bytes.len(),
            Content::Media { size, .. } => {
                streamed += size;
                count += 1;
            }
        }
    }
    if whole > MAX_TOTAL_BYTES {
        return Err(format!("prototype: the images, fonts and shaders are over {MAX_TOTAL_BYTES} bytes together"));
    }
    if count > media::MAX_COUNT || streamed > media::MAX_TOTAL_BYTES {
        return Err(format!(
            "prototype: a device holds at most {} video, audio and caption files, {} bytes together",
            media::MAX_COUNT,
            media::MAX_TOTAL_BYTES
        ));
    }
    Ok(out)
}

/// A file's id, type and bytes.
pub(super) type Image = (String, &'static str, Vec<u8>);

/// The files of `assets` for an app of their own (`prototype_stamp`), media read whole: they go in one APK.
pub(crate) fn app_files(v: Option<&Value>) -> Result<Vec<Image>, String> {
    let file = |a: Asset| match a.content {
        Content::Whole(bytes) => Ok((a.id, a.kind.mime, bytes)),
        Content::Media { path, sha256, .. } => {
            let failed = |e: std::io::Error| format!("prototype: can't read asset `{}` ({}): {e}", a.id, path.display());
            let bytes = std::fs::read(&path).map_err(failed)?;
            if sim_core::desktop_fetch::sha256_hex(&mut bytes.as_slice()).map_err(failed)? != sha256 {
                return Err(format!("prototype: asset `{}` ({}) changed while it was read", a.id, path.display()));
            }
            Ok((a.id, a.kind.mime, bytes))
        }
    };
    assets(v)?.into_iter().map(file).collect()
}

/// The files of `assets` as images for a web page (`prototype_export`).
pub(crate) fn images(v: Option<&Value>) -> Result<Vec<Image>, String> {
    let image = |a: Asset| match a.content {
        Content::Whole(bytes) if a.kind.mime.starts_with("image/") => Ok((a.id, a.kind.mime, bytes)),
        _ => {
            Err(coded("bad_request", format!("prototype: a web page takes PNG, JPEG and WebP images; asset `{}` is {}", a.id, a.kind.mime)))
        }
    };
    assets(v)?.into_iter().map(image).collect()
}

/// Keeps an image the device now has for the web preview, in place of the last one of its id. The oldest go
/// once all of them are over the limit of one call's.
fn keep_image(images: &mut Vec<Image>, a: &Asset, bytes: &[u8]) {
    images.retain(|(id, ..)| *id != a.id);
    // One larger than a page never fits in it.
    if a.kind.mime.starts_with("image/") && bytes.len() < MAX_PAGE_BYTES {
        images.push((a.id.clone(), a.kind.mime, bytes.to_vec()));
    }
    while images.iter().map(|(.., b)| b.len()).sum::<usize>() > MAX_TOTAL_BYTES {
        images.remove(0);
    }
}

/// The file at `path`: its first bytes say whether it is media, which is only read through for its checksum.
fn read(id: &str, path: &str) -> Result<Asset, String> {
    let unreadable = |e: std::io::Error| format!("prototype: can't read asset `{id}` ({path}): {e}");
    let refused = |e: String| format!("prototype: {e}");
    let mut file = File::open(path).map_err(unreadable)?;
    let about = file.metadata().map_err(unreadable)?;
    let mut bytes = Vec::new();
    (&mut file).take(media::HEAD_BYTES as u64).read_to_end(&mut bytes).map_err(unreadable)?;
    let id = id.to_owned();
    // A pipe can't be read twice; it goes on below, and is refused for its type if it holds media.
    if about.is_file() && kind(path, &bytes).is_some_and(|k| k.chunked) {
        let kind = check_sized(&id, path, &bytes, about.len()).map_err(refused)?;
        file.rewind().map_err(unreadable)?;
        let sha256 = sim_core::desktop_fetch::sha256_hex(&mut file).map_err(unreadable)?;
        return Ok(Asset { id, kind, content: Content::Media { path: path.into(), size: about.len(), sha256 } });
    }
    file.read_to_end(&mut bytes).map_err(unreadable)?;
    let kind = check(&id, path, &bytes).map_err(refused)?;
    if kind.chunked {
        return Err(format!("prototype: asset `{id}`: {path} isn't a regular file, which video, audio and captions must be"));
    }
    Ok(Asset { id, kind, content: Content::Whole(bytes) })
}

/// Puts `files` on the device, one after another. A media upload that fails part way is ended on the
/// device too.
pub(super) fn upload(
    state: &mut State,
    device: &str,
    files: &[Asset],
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<Uploaded, String> {
    let mut out = Uploaded::default();
    for a in files {
        let named = |e: String| format!("{e} (while sending asset `{}`; the prototype was not sent)", a.id);
        match &a.content {
            Content::Whole(bytes) => {
                let fields = json!({"id": a.id, "mimeType": a.kind.mime, "dataBase64": encode(bytes)});
                send(state, device, &mut *connect, "put_prototype_asset", fields).map_err(named)?;
                keep_image(&mut state.images, a, bytes);
            }
            Content::Media { path, size, sha256 } => {
                let check = Outgoing::begin(&a.id, a.kind.mime, *size, sha256).map_err(|e| named(format!("prototype: {e}")))?;
                let begin = json!({"id": a.id, "mimeType": a.kind.mime, "size": size, "sha256": sha256});
                out.media_sent = Some(send_media(state, device, path, check, begin, connect).map_err(named)?);
            }
        }
        out.ids.push(a.id.clone());
    }
    Ok(out)
}

/// One chunked upload of the file at `path`: `begin`, its bytes and the commit; returns how they went.
/// One that fails part way is ended on the device too.
pub(super) fn send_media(
    state: &mut State,
    device: &str,
    path: &Path,
    check: Outgoing,
    begin: Value,
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<&'static str, String> {
    let id = begin["id"].as_str().unwrap_or_default().to_owned();
    send(state, device, &mut *connect, "put_prototype_asset_begin", begin)?;
    stream(state, device, &id, path, check, connect).inspect_err(|_| {
        // Best effort: the device drops an unfinished upload itself when the connection goes.
        let _ = send(state, device, &mut *connect, "put_prototype_asset_abort", json!({"id": id}));
    })
}

/// Sends the bytes of an upload the device has begun, and commits it; returns how they went.
fn stream(
    state: &mut State,
    device: &str,
    id: &str,
    path: &Path,
    mut check: Outgoing,
    connect: &mut impl FnMut() -> Result<Link, String>,
) -> Result<&'static str, String> {
    let unreadable = |e: std::io::Error| format!("prototype: can't read {}: {e}", path.display());
    let refused = |e: media::Refused| format!("prototype: {}: {e}", path.display());
    let mut file = File::open(path).map_err(unreadable)?;
    // A container this can't write to is no reason to fail: the socket takes the same bytes.
    let mut left = state.clients.get(device).and_then(Link::media_dir).and_then(|dir| Left::create(dir).ok());
    let mut part = Vec::with_capacity(CHUNK_BYTES);
    let mut offset = 0;
    loop {
        part.clear();
        (&mut file).take(CHUNK_BYTES as u64).read_to_end(&mut part).map_err(unreadable)?;
        if part.is_empty() {
            break;
        }
        check.chunk(offset, &part).map_err(refused)?;
        match &mut left {
            Some(left) => left.file.write_all(&part).map_err(|e| format!("prototype: writing to the app's container: {e}"))?,
            None => {
                let fields = json!({"id": id, "offset": offset, "dataBase64": encode(&part)});
                send(state, device, &mut *connect, "put_prototype_asset_chunk", fields)?;
            }
        }
        offset += part.len() as u64;
    }
    check.finish().map_err(refused)?;
    let mut fields = json!({"id": id});
    if let Some(left) = &left {
        fields["file"] = json!(left.name);
    }
    send(state, device, &mut *connect, "put_prototype_asset_commit", fields)?;
    Ok(if left.is_some() { "file" } else { "chunks" })
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A file left in the app's container for the agent, which takes it away when the upload is committed. It
/// is deleted when this goes and the agent hasn't.
struct Left {
    name: String,
    path: PathBuf,
    file: File,
}

impl Left {
    fn create(dir: &Path) -> std::io::Result<Left> {
        std::fs::create_dir_all(dir)?;
        // The app owns its container: a link it put there must not lead the write somewhere else.
        if !std::fs::symlink_metadata(dir)?.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
        let name = format!("{}{LEFT_FILE}", sim_core::entropy::hex(16)?);
        let path = dir.join(&name);
        let file = File::options().write(true).create_new(true).open(&path)?;
        Ok(Left { name, path, file })
    }
}

impl Drop for Left {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
