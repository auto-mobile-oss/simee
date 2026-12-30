//! Storing a runtime in a bucket (#6104): the image first and the manifest last, so whoever finds a manifest
//! finds its image.
//!
//! - **One good entry**: the image's name has the start of its digest, so two hosts that store at once never
//!   write different bytes to one name. The manifest is written only where there is none (`If-None-Match`),
//!   and an entry with another image is left alone and reported.
//! - **Parts**: an image larger than one part (`Curl::part_bytes`) is a multipart upload, whose parts are sent one
//!   after the other and tried again each on its own. One that is canceled or fails is aborted, which removes its parts.
//!   The request that starts it is let finish for `START_GRACE`: only its answer has the id to abort with.
//! - **What stays**: when the image is there and the manifest isn't, the image stays. Another host that stores
//!   the same one may be about to name it, and the next call finds it and sends only the manifest.

use std::cell::Cell;
use std::fs::File;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use sim_core::curl_retry;

use super::{MAX_REFUSAL_BYTES, Object, Refused, S3Fetch, Signer, curl_failure, encoded, error_code, key_ok, refused_for, with_reason};
use crate::runtime_fetch::{
    Cache, ENTRY_MANIFEST, Entry, Fill, MAX_MANIFEST_BYTES, Request, Sending, entry_dir, entry_manifest, hash_bytes, hex, parse_entry,
    pause, read_bounded, safe_name, sigv4, unique_sibling,
};

/// The most one request sends. S3 takes parts from 5 MB (the last may be smaller) to 5 GB, 10,000 of them, and a
/// file of up to 5 GB in a single request.
pub(in crate::runtime_fetch) const PART_BYTES: u64 = 64 * 1024 * 1024;

/// How long the unfinished upload of a call that failed or was canceled may take to be removed.
const ABORT_LIMIT: Duration = Duration::from_secs(4);

/// How long after a cancel the store may still answer the request that starts an upload.
const START_GRACE: Duration = Duration::from_secs(4);

/// The longest a canceled store takes to undo its upload. A process that was told to end must wait longer than this.
pub const UNDO_LIMIT: Duration = START_GRACE.saturating_add(ABORT_LIMIT);

/// The query of the request that starts a multipart upload.
const STARTS: &str = "uploads=";

/// What removes an upload that simee couldn't.
const REMOVES: &str = "`aws s3api abort-multipart-upload` or a lifecycle rule for incomplete uploads removes it";

/// How many times the manifest is written before a store that keeps answering "at the same time as another" is given up.
const MANIFEST_TRIES: u32 = 4;

/// An entry that is in the bucket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    /// `s3://bucket/key` of its image.
    pub object: String,
    /// It was there already, from another host or an earlier call.
    pub was_there: bool,
}

/// What a bucket has for a runtime.
enum Found {
    Entry(Entry),
    Nothing,
    /// The store answers 403 both for an object that isn't there and for one that may not be read.
    Unknown,
}

/// One request that isn't a download.
struct Ask<'a> {
    method: &'static str,
    /// The object's key.
    key: &'a str,
    /// Encoded, in the order its signature has.
    query: &'a str,
    /// The file that is the body, and its SHA-256.
    body: Option<(&'a Path, &'a str)>,
    headers: &'a [(&'a str, &'a str)],
}

/// What the store answered.
struct Answer {
    headers: String,
    body: String,
}

impl Answer {
    /// The header `name` (lower case).
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.lines().find_map(|l| l.split_once(':').filter(|(n, _)| n.trim().eq_ignore_ascii_case(name))).map(|(_, v)| v.trim())
    }
}

/// The last answer's headers in what curl wrote, after a proxy's and a `100 Continue`.
fn last_headers(all: &str) -> &str {
    let starts = all.match_indices("HTTP/").map(|(at, _)| at).filter(|at| *at == 0 || all[..*at].ends_with('\n'));
    all.get(starts.last().unwrap_or(0)..).unwrap_or_default()
}

/// What a refused write means.
fn refusal(shown: &str, status: u16, code: Option<&'static str>) -> String {
    let why = refused_for(status, code).unwrap_or(match (status, code) {
        (403, _) => "these credentials may not write there (s3:PutObject)",
        (413, _) | (_, Some("EntityTooLarge")) => "the store takes no object of that size",
        (404, Some("NoSuchUpload")) => "the store no longer has the unfinished upload",
        (404, _) => "there is no such bucket",
        _ => "the store didn't take it",
    });
    let code = code.map(|c| format!(", {c}")).unwrap_or_default();
    format!("storing {shown}: {why} (HTTP {status}{code})")
}

/// `a.dmg` as `a-0123456789abcdef.dmg`: one name for these bytes only.
fn object_name(entry: &Entry) -> Result<String, String> {
    let digest = entry.sha256.get(..16).ok_or("the image has no SHA-256")?;
    let name = match safe_name(&entry.name)?.rsplit_once('.') {
        Some((stem, _)) if stem.ends_with(&format!("-{digest}")) => entry.name.clone(),
        Some((stem, ext)) => format!("{stem}-{digest}.{ext}"),
        None => format!("{}-{digest}", entry.name),
    };
    safe_name(&name)?;
    Ok(name)
}

/// Says yes once `canceled` has for `grace`.
fn after<'a>(canceled: &'a dyn Fn() -> bool, grace: Duration) -> impl Fn() -> bool + 'a {
    let since = Cell::new(None::<Instant>);
    move || {
        canceled() && {
            let first = since.get().unwrap_or_else(Instant::now);
            since.set(Some(first));
            first.elapsed() >= grace
        }
    }
}

/// `why`, when the store may have started an upload whose id it didn't tell.
fn maybe_started(why: &str, shown: &str) -> String {
    format!("{why}; the store may have started an upload of {shown} that has no parts and that simee has no id for: {REMOVES}")
}

/// The id in the answer that starts a multipart upload.
fn upload_id(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let id = doc.root_element().children().find(|n| n.tag_name().name() == "UploadId")?.text()?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// A part's tag as the request that ends the upload repeats it: nothing that is XML.
fn tag_ok(tag: &str) -> bool {
    (1..=256).contains(&tag.len()) && tag.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'<' | b'>' | b'&'))
}

/// What ends a multipart upload: its parts' tags, the first part's first.
fn completion(tags: &[String]) -> String {
    let parts: String =
        tags.iter().zip(1..).map(|(tag, n)| format!("<Part><PartNumber>{n}</PartNumber><ETag>{tag}</ETag></Part>")).collect();
    format!("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{parts}</CompleteMultipartUpload>")
}

/// The files one upload uses beside the image; gone when it ends.
struct Files {
    /// A request's body: a part, the list of the parts, or the manifest.
    body: PathBuf,
    reply: PathBuf,
    headers: PathBuf,
}

impl Files {
    fn under(folder: &Path) -> Files {
        let file = |ext| unique_sibling(&folder.join(".upload"), ext);
        Files { body: file("body"), reply: file("reply"), headers: file("headers") }
    }

    fn write(&self, bytes: &[u8]) -> Result<String, String> {
        std::fs::write(&self.body, bytes).map_err(|e| format!("{}: {e}", self.body.display()))?;
        Ok(hash_bytes(bytes))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        for file in [&self.body, &self.reply, &self.headers] {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Copies the next `max` bytes of `from` to `to`, adding them to `whole`. How many there were, and their SHA-256.
fn next_part(from: &mut File, to: &Path, max: u64, whole: &mut Sha256, canceled: &dyn Fn() -> bool) -> Result<(u64, String), String> {
    let failed = |e: std::io::Error| format!("copying a part of the image to {}: {e}", to.display());
    let mut out = File::create(to).map_err(failed)?;
    let (mut from, mut part, mut size, mut buf) = (from.take(max), Sha256::new(), 0, vec![0u8; 1 << 20]);
    loop {
        if canceled() {
            return Err("canceled".into());
        }
        let n = from.read(&mut buf).map_err(failed)?;
        if n == 0 {
            return Ok((size, hex(&part.finalize())));
        }
        out.write_all(&buf[..n]).map_err(failed)?;
        part.update(&buf[..n]);
        whole.update(&buf[..n]);
        size += n as u64;
    }
}

/// One call's upload to a bucket.
struct Upload<'a> {
    s3: &'a S3Fetch<'a>,
    bucket: &'a str,
    endpoint: Option<&'a str>,
    signer: Signer,
    files: Files,
}

impl S3Fetch<'_> {
    /// Stores a runtime in the bucket `cache`. An `Err` says why it isn't there, and that nothing unfinished is
    /// left or what is. `progress` is told the image's bytes that are stored.
    pub fn store(&self, cache: &Cache, fill: &Fill<'_>, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<Stored, String> {
        let Cache::S3 { bucket, prefix, endpoint, region } = cache else {
            return Err(format!("{} isn't on an S3 store", cache.describe()));
        };
        let entry = Entry { name: object_name(fill.entry)?, ..fill.entry.clone() };
        let folder = match entry_dir(fill.os, fill.build) {
            dir if prefix.is_empty() => dir,
            dir => format!("{prefix}/{dir}"),
        };
        let (image, manifest) = (format!("{folder}/{}", entry.name), format!("{folder}/{ENTRY_MANIFEST}"));
        for key in [&image, &manifest] {
            key_ok(key).map_err(|why| format!("'s3://{bucket}/{key}' isn't an object simee writes: {why}"))?;
        }
        let signer = self.signer(region.as_deref(), canceled)?;
        let mut up = Upload { s3: self, bucket, endpoint: endpoint.as_deref(), signer, files: Files::under(fill.scratch) };
        if let Found::Entry(there) = up.find(fill, &manifest, canceled)? {
            return up.same(&there, &entry, &folder, canceled);
        }
        if up.size_of(&image, canceled)? != Some(entry.bytes) {
            up.image(fill.image, &entry, &image, canceled, progress)?;
        }
        progress(entry.bytes);
        up.manifest(fill, &entry, &folder, &manifest, canceled).map_err(|why| {
            format!("{why}; the image is in the bucket as {}, where the next call that stores this runtime finds it", up.shown(&image))
        })
    }
}

impl Upload<'_> {
    fn shown(&self, key: &str) -> String {
        format!("s3://{}/{key}", self.bucket)
    }

    fn object(&self, key: &str) -> Result<Object, String> {
        Object::new(self.bucket, self.endpoint, &self.signer.region, key)
    }

    /// The entry the bucket has for this runtime.
    fn find(&mut self, fill: &Fill<'_>, manifest: &str, canceled: &dyn Fn() -> bool) -> Result<Found, String> {
        let (object, shown) = (self.object(manifest)?, self.shown(manifest));
        let _ = std::fs::remove_file(&self.files.reply);
        let got = self.s3.answer(&mut self.signer, &object, "", &shown, &self.files.reply, MAX_MANIFEST_BYTES, canceled, &|_| {});
        match got {
            Ok(()) => read_bounded(&self.files.reply, MAX_MANIFEST_BYTES)
                .and_then(|text| parse_entry(&text, fill.os, fill.build))
                .map(Found::Entry)
                .map_err(|e| format!("the bucket has something else at {shown}, which simee doesn't replace: {e}")),
            Err(Refused::Status(404, None | Some("NoSuchKey"), _)) => Ok(Found::Nothing),
            Err(Refused::Status(403, None | Some("AccessDenied"), _)) => Ok(Found::Unknown),
            Err(e) => Err(e.said(&shown)),
        }
    }

    /// What there is to say when the bucket has the entry `there` and `ours` was to be stored.
    fn same(&mut self, there: &Entry, ours: &Entry, folder: &str, canceled: &dyn Fn() -> bool) -> Result<Stored, String> {
        let key = format!("{folder}/{}", there.name);
        let (object, entry) = (self.shown(&key), self.shown(folder));
        if (there.bytes, &there.sha256) != (ours.bytes, &ours.sha256) {
            return Err(format!(
                "the bucket already has another image for this build, which simee doesn't replace: {object} has SHA-256 {}, this one {}; \
                 remove {entry}/ there to have this one stored",
                there.sha256, ours.sha256
            ));
        }
        if self.size_of(&key, canceled)? != Some(there.bytes) {
            return Err(format!(
                "the bucket has a manifest for this runtime, but {object} isn't there in the size it gives, or these credentials may not \
                 read it; simee doesn't replace an entry: remove {entry}/ there to have this one stored"
            ));
        }
        Ok(Stored { object, was_there: true })
    }

    /// The size of the object at `key`; `None` when there is none, or the store doesn't say.
    fn size_of(&mut self, key: &str, canceled: &dyn Fn() -> bool) -> Result<Option<u64>, String> {
        match self.send(&Ask { method: "HEAD", key, query: "", body: None, headers: &[] }, canceled) {
            Ok(a) => Ok(a.header("content-length").and_then(|n| n.parse().ok())),
            Err(Refused::Status(..)) => Ok(None),
            Err(Refused::Other(why)) => Err(why),
        }
    }

    /// Uploads the image, whole or in parts.
    fn image(&mut self, image: &Path, entry: &Entry, key: &str, canceled: &dyn Fn() -> bool, progress: &dyn Fn(u64)) -> Result<(), String> {
        let shown = self.shown(key);
        if entry.bytes <= self.s3.curl.part_bytes {
            // The store checks the digest, so an image that isn't the entry's any more is refused.
            let ask = Ask { method: "PUT", key, query: "", body: Some((image, &entry.sha256)), headers: &[] };
            return self.send(&ask, canceled).map(|_| ()).map_err(|e| said(e, &shown));
        }
        if canceled() {
            return Err("canceled".into());
        }
        let start = Ask { method: "POST", key, query: STARTS, body: None, headers: &[] };
        let answer = self.send(&start, &after(canceled, START_GRACE)).map_err(|e| said(e, &shown))?;
        let id = upload_id(&answer.body)
            .ok_or_else(|| maybe_started(&format!("storing {shown}: the store didn't answer with an upload's id"), &shown))?;
        let id = encoded(&id).replace('/', "%2F");
        let sent = self.parts(image, entry, key, &id, canceled, progress);
        sent.map_err(|why| match self.abort(key, &id) {
            Ok(()) => why,
            Err(left) => format!("{why}; the unfinished upload of {shown} couldn't be removed ({left}): {REMOVES}"),
        })
    }

    /// Sends the image's parts and ends the upload `id` (encoded).
    fn parts(
        &mut self,
        image: &Path,
        entry: &Entry,
        key: &str,
        id: &str,
        canceled: &dyn Fn() -> bool,
        progress: &dyn Fn(u64),
    ) -> Result<(), String> {
        let shown = self.shown(key);
        let mut from = File::open(image).map_err(|e| format!("{}: {e}", image.display()))?;
        let (mut whole, mut done, mut tags) = (Sha256::new(), 0, Vec::new());
        let body = self.files.body.clone();
        while done < entry.bytes {
            let (size, digest) = next_part(&mut from, &body, self.s3.curl.part_bytes, &mut whole, canceled)?;
            if size == 0 {
                break;
            }
            let n = tags.len() + 1;
            let query = format!("partNumber={n}&uploadId={id}");
            let ask = Ask { method: "PUT", key, query: &query, body: Some((&body, &digest)), headers: &[] };
            let answer = self.send(&ask, canceled).map_err(|e| said(e, &shown))?;
            let tag = answer.header("etag").filter(|t| tag_ok(t)).ok_or_else(|| format!("storing {shown}: part {n} got no tag"))?;
            tags.push(tag.to_owned());
            done += size;
            progress(done.min(entry.bytes));
        }
        if done != entry.bytes || hex(&whole.finalize()) != entry.sha256 {
            return Err(format!("{} changed while it was uploaded", image.display()));
        }
        let digest = self.files.write(completion(&tags).as_bytes())?;
        let query = format!("uploadId={id}");
        let ended = self.send(&Ask { method: "POST", key, query: &query, body: Some((&body, &digest)), headers: &[] }, canceled);
        match ended {
            Ok(_) => Ok(()),
            // The answer can be lost after the store has put the parts together: a second try then finds no upload.
            Err(_) if self.size_of(key, canceled)? == Some(entry.bytes) => Ok(()),
            Err(e) => Err(said(e, &shown)),
        }
    }

    /// Removes the upload `id` (encoded) and its parts, also after a cancel.
    fn abort(&mut self, key: &str, id: &str) -> Result<(), String> {
        let began = Instant::now();
        let late = || began.elapsed() >= ABORT_LIMIT;
        self.signer.taken();
        let ask = Ask { method: "DELETE", key, query: &format!("uploadId={id}"), body: None, headers: &[] };
        match self.send(&ask, &late) {
            Ok(_) | Err(Refused::Status(404, None | Some("NoSuchUpload"), _)) => Ok(()),
            Err(_) if late() => Err(format!("the store didn't answer in {} s", ABORT_LIMIT.as_secs())),
            Err(Refused::Status(403, code, _)) => {
                let code = code.map(|c| format!(", {c}")).unwrap_or_default();
                Err(format!("these credentials may not (s3:AbortMultipartUpload; HTTP 403{code})"))
            }
            Err(Refused::Status(status, ..)) => Err(format!("HTTP {status}")),
            Err(Refused::Other(why)) => Err(why),
        }
    }

    /// Writes the manifest where there is none.
    fn manifest(&mut self, fill: &Fill<'_>, entry: &Entry, folder: &str, key: &str, canceled: &dyn Fn() -> bool) -> Result<Stored, String> {
        let shown = self.shown(key);
        let body = self.files.body.clone();
        let digest = self.files.write(entry_manifest(fill.os, fill.build, entry).as_bytes())?;
        let mut headers: &[(&str, &str)] = &[("if-none-match", "*")];
        for tried in 1.. {
            let ask = Ask { method: "PUT", key, query: "", body: Some((&body, &digest)), headers };
            let refused = match self.send(&ask, canceled) {
                Ok(_) => return Ok(Stored { object: self.shown(&format!("{folder}/{}", entry.name)), was_there: false }),
                Err(e) => e,
            };
            let Refused::Status(status @ (409 | 412 | 501), ..) = refused else { return Err(said(refused, &shown)) };
            if tried == MANIFEST_TRIES {
                return Err(said(refused, &shown));
            }
            // Another host was faster (412) or writes now (409), or the store knows no such condition (501).
            match self.find(fill, key, canceled)? {
                Found::Entry(there) => return self.same(&there, entry, folder, canceled),
                Found::Nothing if status == 501 => headers = &[],
                Found::Unknown if status != 409 => {
                    let why = if status == 412 { "there is one already" } else { "the store can't write only where there is none" };
                    return Err(format!("storing {shown}: {why}, and these credentials may not read it (s3:GetObject)"));
                }
                Found::Nothing | Found::Unknown => pause(Duration::from_secs(1).min(self.s3.curl.longest_wait), canceled)?,
            }
        }
        unreachable!("the last try returns")
    }

    /// Sends one request until the store takes it, or no other try would help.
    fn send(&mut self, ask: &Ask<'_>, canceled: &dyn Fn() -> bool) -> Result<Answer, Refused> {
        let (s3, object) = (self.s3, self.object(ask.key)?);
        let url = if ask.query.is_empty() { object.url() } else { format!("{}?{}", object.url(), ask.query) };
        // A POST without a body still says that its length is 0, by an empty file.
        let (body, digest) = match ask.body {
            Some((file, digest)) => (Some(file.to_owned()), digest.to_owned()),
            None if ask.method == "POST" => (Some(self.files.body.clone()), self.files.write(b"")?),
            None => (None, hash_bytes(b"")),
        };
        // To put the parts of a large image together a store may need minutes before it answers.
        let stall_secs = if ask.method == "POST" { s3.curl.stall_secs.saturating_mul(10) } else { s3.curl.stall_secs };
        let starts = ask.query == STARTS;
        let (mut retried, mut http1) = (0, false);
        loop {
            s3.renew(&mut self.signer, canceled)?;
            for file in [&self.files.reply, &self.files.headers] {
                let _ = std::fs::remove_file(file);
            }
            let signed = sigv4::Ask { method: ask.method, path: &object.path, query: ask.query, body: &digest, headers: ask.headers };
            let request = Request {
                url: url.clone(),
                shown: self.shown(ask.key),
                headers: sigv4::s3(&self.signer.credentials, &object.host, &signed, &self.signer.region, (s3.now)()),
                direct: true,
                send: Some(Sending {
                    method: ask.method,
                    body: body.clone(),
                    headers_to: self.files.headers.clone(),
                    stall_secs,
                    own_group: starts,
                }),
            };
            // curl also holds the size a HEAD answers against the limit.
            let limit = if ask.method == "HEAD" { i64::MAX as u64 } else { MAX_REFUSAL_BYTES };
            let tried = s3
                .curl
                .once(&request, &self.files.reply, limit, http1, canceled, &|_| {})
                .map_err(|why| if starts && canceled() { maybe_started(&why, &request.shown) } else { why })?;
            let read = |file: &Path| read_bounded(file, MAX_REFUSAL_BYTES).unwrap_or_default();
            let reply = if ask.method == "HEAD" { String::new() } else { read(&self.files.reply) };
            let again = match tried.http {
                // The end of a multipart upload can be answered with 200 and an error.
                Some(200..=299) if tried.exit.success() && !reply.contains("<Error>") => {
                    self.signer.taken();
                    return Ok(Answer { headers: last_headers(&read(&self.files.headers)).to_owned(), body: reply });
                }
                Some(status) if status >= 300 || (status >= 200 && tried.exit.success()) => {
                    if s3.refreshed(&mut self.signer, status, canceled)? {
                        continue;
                    }
                    let as_failed = if status < 300 { 500 } else { status };
                    // 501 is no passing failure, and 5xx otherwise is.
                    (status != 501)
                        .then(|| curl_retry::retry(Some(22), Some(as_failed), retried))
                        .flatten()
                        .ok_or_else(|| self.signer.refused(status, error_code(&reply)))?
                }
                // A Ctrl-C at a terminal reaches curl too.
                _ if canceled() => return Err("canceled".to_owned().into()),
                _ => {
                    // 55 is a connection that broke while curl was sending, which 56 is for receiving.
                    let code = tried.exit.code().map(|c| if c == 55 { 56 } else { c });
                    // Sent again it could start a second upload. These four say that there was no connection to send it on.
                    if starts && !matches!(code, Some(5 | 6 | 7 | 35)) {
                        return Err(maybe_started(&format!("storing {}: {}", request.shown, curl_failure(code)), &request.shown).into());
                    }
                    curl_retry::retry(code, None, retried).ok_or_else(|| format!("storing {}: {}", request.shown, curl_failure(code)))?
                }
            };
            retried += 1;
            http1 |= again.http1;
            pause(again.delay.min(s3.curl.longest_wait), canceled)?;
        }
    }
}

fn said(refused: Refused, shown: &str) -> String {
    match refused {
        Refused::Status(status, code, none_new) => with_reason(refusal(shown, status, code), none_new),
        Refused::Other(why) => why,
    }
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
