//! `.xip` archives built in a test: xar, pbzx and odc cpio, with the checksums Apple's carry. No signature:
//! a test that needs one answers for `pkgutil`.

#![allow(clippy::unwrap_used)]

use std::io::Write;

use sha1::{Digest, Sha1};

/// One odc entry.
pub fn odc(name: &str, mode: u32, ino: u64, nlink: u64, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"070707");
    for (value, width) in [
        (1, 6),
        (ino, 6),
        (u64::from(mode), 6),
        (0, 6),
        (0, 6),
        (nlink, 6),
        (0, 6),
        (1_700_000_000, 11),
        (name.len() as u64 + 1, 6),
        (data.len() as u64, 11),
    ] {
        v.extend_from_slice(format!("{value:0width$o}").as_bytes());
    }
    v.extend_from_slice(name.as_bytes());
    v.push(0);
    v.extend_from_slice(data);
    v
}

/// An archive of (name, mode, inode, links, bytes).
pub fn cpio(entries: &[(&str, u32, u64, u64, &[u8])]) -> Vec<u8> {
    let mut v: Vec<u8> = entries.iter().flat_map(|e| odc(e.0, e.1, e.2, e.3, e.4)).collect();
    v.extend(odc("TRAILER!!!", 0, 0, 1, b""));
    v
}

/// `data` as an xz stream.
pub fn xz(data: &[u8]) -> Vec<u8> {
    let mut w = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

/// A pbzx stream cutting `payload` every `step` bytes; every third chunk is stored raw.
pub fn pbzx(payload: &[u8], step: usize) -> Vec<u8> {
    let mut v = b"pbzx".to_vec();
    v.extend((step as u64).to_be_bytes());
    for (i, part) in payload.chunks(step).enumerate() {
        let stored = if i % 3 == 2 { part.to_vec() } else { xz(part) };
        v.extend((part.len() as u64).to_be_bytes());
        v.extend((stored.len() as u64).to_be_bytes());
        v.extend(stored);
    }
    v
}

fn sha1(bytes: &[u8]) -> Vec<u8> {
    Sha1::digest(bytes).to_vec()
}

/// A xar holding `members` as (name, bytes), stored as is, with the checksums Apple's have.
pub fn xar(members: &[(&str, &[u8])]) -> Vec<u8> {
    xar_with(members, |toc| toc)
}

/// [`xar`] whose table of contents `edit` changed before its checksum was made.
pub fn xar_with(members: &[(&str, &[u8])], edit: impl FnOnce(String) -> String) -> Vec<u8> {
    let mut heap = Vec::new();
    let mut toc = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><xar><toc><checksum style=\"sha1\"><offset>0</offset><size>20</size></checksum>",
    );
    for (i, (name, bytes)) in members.iter().enumerate() {
        toc.push_str(&format!(
            "<file id=\"{}\"><name>{name}</name><type>file</type><data><offset>{}</offset><length>{}</length><size>{}</size><encoding style=\"application/octet-stream\"/><extracted-checksum style=\"sha1\">{sum}</extracted-checksum><archived-checksum style=\"sha1\">{sum}</archived-checksum></data></file>",
            i + 1,
            heap.len() + 20,
            bytes.len(),
            bytes.len(),
            sum = sha1(bytes).iter().map(|b| format!("{b:02x}")).collect::<String>()
        ));
        heap.extend_from_slice(bytes);
    }
    toc.push_str("</toc></xar>");
    let toc = edit(toc);
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(toc.as_bytes()).unwrap();
    let packed = z.finish().unwrap();
    let mut v = Vec::new();
    v.extend(b"xar!");
    v.extend(28u16.to_be_bytes());
    v.extend(1u16.to_be_bytes());
    v.extend((packed.len() as u64).to_be_bytes());
    v.extend((toc.len() as u64).to_be_bytes());
    v.extend(1u32.to_be_bytes());
    let sum = sha1(&packed);
    v.extend(packed);
    v.extend(sum);
    v.extend(heap);
    v
}

/// An xip whose payload is `payload`, in chunks of `step` bytes.
pub fn xip(payload: &[u8], step: usize) -> Vec<u8> {
    xar(&[("Metadata", b"<plist/>"), ("Content", &pbzx(payload, step))])
}
