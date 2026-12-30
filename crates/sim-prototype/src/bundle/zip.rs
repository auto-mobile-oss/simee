//! The zip layer: the central directory and local headers read strictly, then each entry inflated
//! under byte budgets. Every offset is bounds-checked before it is read. A stored entry is handed
//! back as a slice of the archive, so a 64 MiB media file is never copied here.

use super::{
    BundleCode as C, MAX_COMPRESSED_BYTES, MAX_ENTRIES, MAX_FONT_BYTES, MAX_IMAGE_BYTES, MAX_MANIFEST_BYTES, MAX_MEDIA_ENTRIES,
    MAX_MEDIA_TOTAL_BYTES, MAX_PLAIN_BYTES, MAX_PLAIN_ENTRIES, MAX_RATIO, MAX_SPEC_BYTES, Result, fail, require,
};
use crate::asset::media_cap;
use flate2::{Decompress, FlushDecompress, Status};
use std::borrow::Cow;

/// The entries' names and bytes, in directory order.
pub(super) struct Files<'a>(Vec<(String, Cow<'a, [u8]>)>);

impl<'a> Files<'a> {
    pub(super) fn get(&self, name: &str) -> Option<&Cow<'a, [u8]>> {
        self.0.iter().find(|(entry, _)| entry == name).map(|(_, bytes)| bytes)
    }

    pub(super) fn take(&mut self, name: &str) -> Option<Cow<'a, [u8]>> {
        self.0.iter_mut().find(|(entry, _)| entry == name).map(|(_, bytes)| std::mem::take(bytes))
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(name, _)| name.as_str())
    }
}

/// Media entries are stored only, so an importer never inflates a large file.
fn is_media(name: &str) -> bool {
    name.starts_with("media/")
}

struct Entry {
    name: String,
    flags: usize,
    method: usize,
    crc: u32,
    compressed: usize,
    expanded: usize,
    offset: usize,
    start: usize,
    end: usize,
}

struct Directory<'a> {
    bytes: &'a [u8],
}

impl Directory<'_> {
    // A read past the end is a header that points outside the archive.
    fn u16(&self, at: usize) -> Result<usize> {
        match self.bytes.get(at..at + 2) {
            Some(b) => Ok(usize::from(b[0]) | usize::from(b[1]) << 8),
            None => require(false, C::HeaderMismatch, None).map(|()| 0),
        }
    }

    fn u32(&self, at: usize) -> Result<usize> {
        Ok(self.u16(at)? | self.u16(at + 2)? << 16)
    }

    fn read(&self) -> Result<Vec<Entry>> {
        let end = self.end_of_directory()?;
        let directory = self.u32(end + 16)?;
        require(directory + self.u32(end + 12)? == end, C::HeaderMismatch, None)?;
        let mut entries: Vec<Entry> = Vec::new();
        let mut names = std::collections::BTreeSet::new();
        let mut media = 0;
        let mut position = directory;
        for _ in 0..self.u16(end + 10)? {
            let (entry, next) = self.central(position, end)?;
            media += usize::from(is_media(&entry.name));
            let plain = entries.len() + 1 - media;
            require(media <= MAX_MEDIA_ENTRIES && plain <= MAX_PLAIN_ENTRIES, C::TooManyEntries, None)?;
            require(names.insert(entry.name.to_lowercase()), C::DuplicateEntry, Some(&entry.name))?;
            entries.push(entry);
            position = next;
        }
        require(position == end, C::HeaderMismatch, None)?;
        for entry in &mut entries {
            require(!entry.name.ends_with(".agsl"), C::CustomShadersUnsupported, Some(&entry.name))?;
            require(allowed_name(&entry.name), C::EntryNotAllowed, Some(&entry.name))?;
            self.local(entry, directory)?;
        }
        let mut order: Vec<&Entry> = entries.iter().collect();
        order.sort_by_key(|entry| entry.offset);
        let mut previous_end = 0;
        for entry in order {
            require(entry.offset == previous_end, C::HeaderMismatch, Some(&entry.name))?;
            previous_end = entry.end;
        }
        require(previous_end == directory, C::HeaderMismatch, None)?;
        Ok(entries)
    }

    fn end_of_directory(&self) -> Result<usize> {
        let bytes = self.bytes;
        let mut positions = Vec::new();
        if bytes.len() >= 4 {
            for position in bytes.len().saturating_sub(65557)..=bytes.len() - 4 {
                if bytes[position..position + 4] == [0x50, 0x4B, 0x05, 0x06] {
                    positions.push(position);
                }
            }
        }
        require(positions.len() == 1, C::NotAZip, None)?;
        let end = positions[0];
        require(end + 22 <= bytes.len(), C::NotAZip, None)?;
        require(end < 20 || self.u32(end - 20)? != 0x0706_4B50, C::Zip64Unsupported, None)?;
        let comment = self.u16(end + 20)?;
        require(end + 22 + comment == bytes.len(), C::TrailingBytes, None)?;
        require(comment == 0, C::ExtraFieldForbidden, None)?;
        require(self.u16(end + 4)? == 0 && self.u16(end + 6)? == 0, C::MultiDisk, None)?;
        require(self.u16(end + 8)? == self.u16(end + 10)?, C::MultiDisk, None)?;
        require(
            self.u16(end + 10)? != 0xFFFF && self.u32(end + 12)? != 0xFFFF_FFFF && self.u32(end + 16)? != 0xFFFF_FFFF,
            C::Zip64Unsupported,
            None,
        )?;
        require(self.u16(end + 10)? <= MAX_ENTRIES, C::TooManyEntries, None)?;
        Ok(end)
    }

    fn central(&self, position: usize, end: usize) -> Result<(Entry, usize)> {
        require(position + 46 <= end && self.u32(position)? == 0x0201_4B50, C::HeaderMismatch, None)?;
        let name_len = self.u16(position + 28)?;
        let next = position + 46 + name_len + self.u16(position + 30)? + self.u16(position + 32)?;
        require(next <= end, C::HeaderMismatch, None)?;
        let name = safe_name(&self.bytes[position + 46..position + 46 + name_len])?;
        let entry = Entry {
            flags: self.u16(position + 8)?,
            method: self.u16(position + 10)?,
            crc: self.u32(position + 16)? as u32,
            compressed: self.u32(position + 20)?,
            expanded: self.u32(position + 24)?,
            offset: self.u32(position + 42)?,
            start: 0,
            end: 0,
            name,
        };
        let name = entry.name.as_str();
        let attributes = self.u32(position + 38)?;
        let kind = (attributes >> 16) & 0xF000;
        require((kind == 0 || kind == 0x8000) && attributes & 0x10 == 0, C::LinkEntry, Some(name))?;
        require(entry.flags & 0x41 == 0, C::EncryptedEntry, Some(name))?;
        require(entry.method == 0 || (entry.method == 8 && !is_media(name)), C::MethodUnsupported, Some(name))?;
        require(self.u16(position + 34)? == 0, C::MultiDisk, Some(name))?;
        require(
            entry.compressed != 0xFFFF_FFFF && entry.expanded != 0xFFFF_FFFF && entry.offset != 0xFFFF_FFFF && self.u16(position + 6)? < 45,
            C::Zip64Unsupported,
            Some(name),
        )?;
        require(self.u16(position + 30)? == 0 && self.u16(position + 32)? == 0, C::ExtraFieldForbidden, Some(name))?;
        require(entry.flags & !0x0806 == 0, C::HeaderMismatch, Some(name))?;
        Ok((entry, next))
    }

    fn local(&self, entry: &mut Entry, directory: usize) -> Result<()> {
        let position = entry.offset;
        let path = entry.name.as_str();
        require(position + 30 <= directory && self.u32(position)? == 0x0403_4B50, C::HeaderMismatch, Some(path))?;
        let name_end = position + 30 + self.u16(position + 26)?;
        require(name_end <= directory, C::HeaderMismatch, Some(path))?;
        require(self.u16(position + 28)? == 0, C::ExtraFieldForbidden, Some(path))?;
        require(&self.bytes[position + 30..name_end] == path.as_bytes(), C::HeaderMismatch, Some(path))?;
        require(
            self.u16(position + 6)? == entry.flags
                && self.u16(position + 8)? == entry.method
                && self.u32(position + 14)? == entry.crc as usize
                && self.u32(position + 18)? == entry.compressed
                && self.u32(position + 22)? == entry.expanded,
            C::HeaderMismatch,
            Some(path),
        )?;
        require(self.u16(position + 4)? < 45, C::Zip64Unsupported, Some(path))?;
        entry.start = name_end;
        entry.end = name_end + entry.compressed;
        require(entry.end <= directory, C::HeaderMismatch, Some(path))
    }
}

fn safe_name(raw: &[u8]) -> Result<String> {
    let name = String::from_utf8_lossy(raw).into_owned();
    let forbidden = |name: &str| super::BundleError::new(C::EntryNameForbidden, name.to_owned());
    if raw.iter().any(|&b| b == 0 || b > 127) || name.contains('\\') {
        return Err(forbidden(&name));
    }
    if name.starts_with('/') || name.split('/').any(|part| part == "..") || name.contains("__MACOSX") || name.ends_with('/') {
        return Err(forbidden(&name));
    }
    Ok(name)
}

fn hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `bundle.json`, `spec.json`, `assets/<sha>.(png|jpg|webp)`, `fonts/<sha>.(ttf|otf)` or
/// `media/<sha>.(mp4|webm|m4a|mp3|ogg|vtt)`.
fn allowed_name(name: &str) -> bool {
    let stem = |rest: &str, extensions: &[&str]| {
        rest.split_once('.').is_some_and(|(hash, extension)| hex64(hash) && extensions.contains(&extension))
    };
    match name {
        "bundle.json" | "spec.json" => true,
        _ => {
            name.strip_prefix("assets/").is_some_and(|rest| stem(rest, &["png", "jpg", "webp"]))
                || name.strip_prefix("fonts/").is_some_and(|rest| stem(rest, &["ttf", "otf"]))
                || name.strip_prefix("media/").is_some_and(|rest| stem(rest, &["mp4", "webm", "m4a", "mp3", "ogg", "vtt"]))
        }
    }
}

fn cap(name: &str) -> usize {
    match name {
        "spec.json" => MAX_SPEC_BYTES,
        "bundle.json" => MAX_MANIFEST_BYTES,
        _ if name.starts_with("fonts/") => MAX_FONT_BYTES,
        _ if is_media(name) => media_cap(if name.ends_with(".vtt") { "text/vtt" } else { "video/mp4" }).unwrap_or_default(),
        _ => MAX_IMAGE_BYTES,
    }
}

/// Reads the archive. Media has a budget of its own: what everything else may expand to, and the
/// compression ratio, count only the other entries, so a stored video can't pay for a bomb.
pub(super) fn read(data: &[u8]) -> Result<Files<'_>> {
    require(data.len() <= MAX_COMPRESSED_BYTES, C::ArchiveTooLarge, None)?;
    let directory = Directory { bytes: data };
    let entries = directory.read()?;
    let compressed_total: i64 = entries.iter().filter(|entry| !is_media(&entry.name)).map(|entry| entry.compressed as i64).sum();
    let (mut plain, mut media) = (0i64, 0i64);
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let cap = cap(&entry.name) as i64;
        require(entry.expanded as i64 <= cap, C::EntryTooLarge, Some(&entry.name))?;
        // The smallest remaining budget decides the refusal; a tie goes to the earlier one.
        let totals = if is_media(&entry.name) {
            &[(MAX_MEDIA_TOTAL_BYTES as i64 - media, C::ExpandedTooLarge)][..]
        } else {
            &[(MAX_PLAIN_BYTES as i64 - plain, C::ExpandedTooLarge), (compressed_total * MAX_RATIO as i64 - plain, C::RatioExceeded)]
        };
        let (limit, code) = totals.iter().fold((cap, C::EntryTooLarge), |best, &next| if next.0 < best.0 { next } else { best });
        let input = &data[entry.start..entry.end];
        let output = if entry.method == 0 {
            require(input.len() as i64 <= limit, code, Some(&entry.name))?;
            Cow::Borrowed(input)
        } else {
            Cow::Owned(inflate(input, limit, code, &entry.name)?)
        };
        *if is_media(&entry.name) { &mut media } else { &mut plain } += output.len() as i64;
        require(output.len() == entry.expanded, C::SizeMismatch, Some(&entry.name))?;
        require(crc32fast::hash(&output) == entry.crc, C::CrcMismatch, Some(&entry.name))?;
        out.push((entry.name, output));
    }
    Ok(Files(out))
}

/// Raw DEFLATE that must end exactly at the end of `input`; output past `limit` is `code`.
fn inflate(input: &[u8], limit: i64, code: C, path: &str) -> Result<Vec<u8>> {
    require(limit >= 0, code, Some(path))?;
    let limit = limit as usize;
    let mut stream = Decompress::new(false);
    let mut output: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        let (in_before, out_before) = (stream.total_in(), stream.total_out());
        let consumed = in_before as usize;
        let status = stream.decompress(&input[consumed..], &mut chunk, FlushDecompress::Finish);
        let written = (stream.total_out() - out_before) as usize;
        output.extend_from_slice(&chunk[..written]);
        require(output.len() <= limit, code, Some(path))?;
        match status {
            Ok(Status::StreamEnd) => {
                require(stream.total_in() as usize == input.len(), C::SizeMismatch, Some(path))?;
                return Ok(output);
            }
            Ok(_) if written > 0 || stream.total_in() > in_before => {}
            _ => return fail(C::SizeMismatch, path),
        }
    }
}
