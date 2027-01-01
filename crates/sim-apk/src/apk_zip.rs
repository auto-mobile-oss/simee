//! An APK's ZIP taken apart and written again (#4050): entries nothing changes keep their compressed
//! bytes, so a 23 MB app is a copy and not a recompression, and every stored file starts where
//! `zipalign -P 16 4` would put it (4 bytes, 16 KB for a native library).
//!
//! The archive is a file a user names, so every offset and length is checked, and an entry inflates to
//! no more than its caller allows. Encrypted and ZIP64 archives are refused.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{Read as _, Write as _};

use crate::apk_sign::{TAIL_LEN, end_record};

/// The largest template read.
pub const MAX_APK: usize = 256 << 20;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;
/// 1980-01-01, the first day a ZIP can say: the same input gives the same archive.
const DATE: u16 = 0x0021;
/// The extra field that pads a stored file to its alignment (`apksigner` writes and reads it too).
const ALIGNMENT_EXTRA: u16 = 0xd935;

/// One file in the archive.
#[derive(Clone, Debug)]
pub struct File<'a> {
    pub name: String,
    method: u16,
    crc: u32,
    size: u32,
    data: Cow<'a, [u8]>,
}

/// An archive's files, in order.
#[derive(Clone, Debug, Default)]
pub struct Archive<'a> {
    pub files: Vec<File<'a>>,
}

fn half(b: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn crc(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

/// Whether `name` is a plain path inside the archive.
fn contained(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('/') && !name.contains(['\\', '\0']) && !name.split('/').any(|part| part == ".." || part == ".")
}

/// The index of an entry's local file header's data.
fn data_start(apk: &[u8], local: usize) -> Option<usize> {
    let h = apk.get(local..local.checked_add(30)?).filter(|h| h.starts_with(b"PK\x03\x04"))?;
    Some(local + 30 + half(h, 26) + half(h, 28))
}

impl<'a> Archive<'a> {
    pub fn read(apk: &'a [u8]) -> Result<Archive<'a>, String> {
        if apk.len() > MAX_APK {
            return Err(format!("it is {} bytes; at most {MAX_APK} are read", apk.len()));
        }
        let tail = &apk[apk.len().saturating_sub(TAIL_LEN as usize)..];
        let (offset, size) = end_record(tail).ok_or("it isn't a ZIP archive (or it is a ZIP64 one)")?;
        let range = usize::try_from(offset).ok().zip(usize::try_from(size).ok()).and_then(|(o, s)| Some(o..o.checked_add(s)?));
        let mut rest = range.and_then(|r| apk.get(r)).ok_or("its central directory is outside the file")?;
        let (mut files, mut names) = (Vec::new(), HashSet::new());
        while !rest.is_empty() {
            let damaged = || format!("its central directory is damaged at entry {}", files.len());
            let h = rest.get(..46).filter(|h| h.starts_with(b"PK\x01\x02")).ok_or_else(damaged)?;
            let whole = 46 + half(h, 28) + half(h, 30) + half(h, 32);
            let name = rest.get(..whole).and_then(|r| std::str::from_utf8(&r[46..46 + half(h, 28)]).ok()).ok_or_else(damaged)?;
            let (method, crc, packed, size, local) = (half(h, 10) as u16, word(h, 16), word(h, 20), word(h, 24), word(h, 42));
            if half(h, 8) & 1 != 0 || !matches!(method, STORED | DEFLATED) || [packed, size, local].contains(&u32::MAX) {
                return Err(format!("`{name}` is encrypted, ZIP64 or packed in a way Android doesn't read"));
            }
            if !contained(name) {
                return Err(format!("`{name}` isn't a path inside the archive"));
            }
            if !names.insert(name) {
                return Err(format!("it holds `{name}` twice"));
            }
            let data = usize::try_from(local).ok().and_then(|l| data_start(apk, l));
            let data =
                data.zip(usize::try_from(packed).ok()).and_then(|(at, len)| apk.get(at..at.checked_add(len)?)).ok_or_else(damaged)?;
            if method == STORED && size != packed {
                return Err(damaged());
            }
            files.push(File { name: name.to_owned(), method, crc, size, data: Cow::Borrowed(data) });
            rest = &rest[whole..];
        }
        Ok(Archive { files })
    }

    /// The bytes of the file `name`, unpacked and checked; at most `max` of them.
    pub fn get(&self, name: &str, max: usize) -> Result<Vec<u8>, String> {
        let f = self.files.iter().find(|f| f.name == name).ok_or_else(|| format!("it has no `{name}`"))?;
        if f.size as usize > max {
            return Err(format!("its `{name}` is {} bytes; at most {max} are read", f.size));
        }
        let mut out = Vec::new();
        if f.method == STORED {
            out.extend_from_slice(&f.data);
        } else {
            let read = flate2::read::DeflateDecoder::new(&f.data[..]).take(u64::from(f.size) + 1).read_to_end(&mut out);
            read.map_err(|e| format!("its `{name}` doesn't unpack: {e}"))?;
        }
        if out.len() != f.size as usize || crc(&out) != f.crc {
            return Err(format!("its `{name}` is damaged (its checksum doesn't match)"));
        }
        Ok(out)
    }

    /// Puts `bytes` at `name`, in the place of the file there or at the end, deflated when `pack`.
    pub fn put(&mut self, name: &str, bytes: Vec<u8>, pack: bool) -> Result<(), String> {
        let size = u32::try_from(bytes.len()).map_err(|_| format!("`{name}` is too large for an APK"))?;
        let crc = crc(&bytes);
        let mut file = File { name: name.to_owned(), method: STORED, crc, size, data: Cow::Owned(bytes) };
        if pack {
            let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            let packed = z.write_all(&file.data).and_then(|()| z.finish()).map_err(|e| format!("packing `{name}`: {e}"))?;
            if packed.len() < file.data.len() {
                (file.method, file.data) = (DEFLATED, Cow::Owned(packed));
            }
        }
        match self.files.iter_mut().find(|f| f.name == name) {
            Some(old) => *old = file,
            None => self.files.push(file),
        }
        Ok(())
    }

    /// The archive's bytes, with no signature.
    pub fn write(&self) -> Result<Vec<u8>, String> {
        let total: usize = self.files.iter().map(|f| f.data.len() + 2 * f.name.len() + 128).sum();
        let (mut out, mut directory) = (Vec::with_capacity(total), Vec::new());
        for f in &self.files {
            let name = u16::try_from(f.name.len()).map_err(|_| format!("`{}` is too long a name", f.name))?;
            let start = u32::try_from(out.len()).map_err(|_| "the app would be over 4 GB")?;
            let packed = u32::try_from(f.data.len()).map_err(|_| "the app would be over 4 GB")?;
            // What both headers say: version, flags (UTF-8 names), method, time, date, checksum, sizes, name length.
            let mut shared = Vec::with_capacity(24);
            for h in [20, 0x0800, f.method, 0, DATE] {
                shared.extend(h.to_le_bytes());
            }
            for w in [f.crc, packed, f.size] {
                shared.extend(w.to_le_bytes());
            }
            shared.extend(name.to_le_bytes());
            let extra = if f.method == STORED { alignment(out.len() + 30 + f.name.len(), &f.name) } else { Vec::new() };
            out.extend(b"PK\x03\x04");
            out.extend(&shared);
            out.extend((extra.len() as u16).to_le_bytes());
            out.extend(f.name.as_bytes());
            out.extend(&extra);
            out.extend_from_slice(&f.data);
            directory.extend(b"PK\x01\x02");
            directory.extend(20u16.to_le_bytes());
            directory.extend(&shared);
            // No extra field, comment, disk or attributes.
            directory.extend([0; 12]);
            directory.extend(start.to_le_bytes());
            directory.extend(f.name.as_bytes());
        }
        let count = u16::try_from(self.files.len()).ok().filter(|n| *n != u16::MAX).ok_or("the app would hold over 65,534 files")?;
        let at = u32::try_from(out.len())
            .ok()
            .filter(|_| out.len() + directory.len() < u32::MAX as usize)
            .ok_or("the app would be over 4 GB")?;
        let size = directory.len() as u32;
        out.append(&mut directory);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend([count.to_le_bytes(), count.to_le_bytes()].concat());
        out.extend([size.to_le_bytes(), at.to_le_bytes()].concat());
        out.extend([0, 0]);
        Ok(out)
    }
}

/// The extra field that moves a stored file's data from `at` to its alignment; empty when it is there.
fn alignment(at: usize, name: &str) -> Vec<u8> {
    let to: usize = if name.ends_with(".so") { 16 << 10 } else { 4 };
    if at.is_multiple_of(to) {
        return Vec::new();
    }
    // The field's id, its length and the alignment it says, then zeros.
    let len = (at + 6).next_multiple_of(to) - at;
    let mut out = Vec::with_capacity(len);
    for h in [ALIGNMENT_EXTRA, (len - 4) as u16, to as u16] {
        out.extend(h.to_le_bytes());
    }
    out.resize(len, 0);
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::apk_stamp::testing::TEMPLATE;

    #[test]
    fn an_archive_written_again_holds_the_same_files_aligned() {
        let mut a = Archive::read(TEMPLATE).unwrap();
        a.put("assets/new.json", b"[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]".to_vec(), true).unwrap();
        a.put("classes.dex", b"other".to_vec(), true).unwrap();
        let out = a.write().unwrap();
        let b = Archive::read(&out).unwrap();
        assert_eq!(a.files.iter().map(|f| &f.name).collect::<Vec<_>>(), b.files.iter().map(|f| &f.name).collect::<Vec<_>>());
        for f in &b.files {
            assert_eq!(a.get(&f.name, 1 << 20).unwrap(), b.get(&f.name, 1 << 20).unwrap(), "{}", f.name);
            let at = f.data.as_ptr() as usize - out.as_ptr() as usize;
            let to = if f.name.ends_with(".so") { 16384 } else { 4 };
            assert!(f.method == DEFLATED || at.is_multiple_of(to), "{} starts at {at}", f.name);
        }
        assert_eq!(b.get("classes.dex", 10).unwrap(), b"other");
        // Another reader's view of the same bytes.
        let (offset, size) = end_record(&out).unwrap();
        let listed = crate::apk_sign::listed(&out[offset as usize..(offset + size) as usize]).filter(|l| l.plain).count();
        assert_eq!(listed, b.files.len());
    }

    #[test]
    fn what_cannot_be_trusted_is_refused() {
        let zip = |names: &[&str]| crate::apk_sign::testing::zip(&names.iter().map(|n| (*n, b"x".as_slice(), false)).collect::<Vec<_>>());
        for (bytes, why) in [
            (zip(&["a", "a"]), "twice"),
            (zip(&["../a"]), "isn't a path"),
            (zip(&["/a"]), "isn't a path"),
            (b"not a zip".to_vec(), "isn't a ZIP"),
        ] {
            assert!(Archive::read(&bytes).unwrap_err().contains(why), "{why}");
        }
        let one = zip(&["a"]);
        assert!(Archive::read(&one).unwrap().get("a", 0).unwrap_err().contains("at most 0"));
        assert!(Archive::read(&one).unwrap().get("b", 9).unwrap_err().contains("no `b`"));
    }

    #[test]
    fn a_damaged_archive_is_an_error_and_never_a_panic() {
        for at in 0..TEMPLATE.len() {
            // The ends hold the headers; the middle is packed data.
            if at > 2000 && at + 3000 < TEMPLATE.len() && at % 7 != 0 {
                continue;
            }
            let mut bad = TEMPLATE.to_vec();
            bad[at] ^= 0xff;
            if let Ok(a) = Archive::read(&bad) {
                for f in &a.files {
                    let _ = a.get(&f.name, 1 << 16);
                }
            }
        }
    }
}
