//! The A64 code of an installed system image, as words and how often each occurs. Nothing but those
//! is written: no file or byte of the image can be rebuilt from them.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

use emu_ext4::{erofs, read};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Where the code came from.
const KINDS: [&str; 5] = ["kernel", "modules", "native", "apk", "oat"];
const KERNEL: usize = 0;
const MODULES: usize = 1;
const NATIVE: usize = 2;
const APK: usize = 3;
const OAT: usize = 4;

#[derive(Default)]
struct Code {
    words: [HashMap<u32, u64>; 5],
    files: [u64; 5],
}

impl Code {
    fn add(&mut self, kind: usize, bytes: &[u8]) {
        for w in bytes.as_chunks::<4>().0 {
            *self.words[kind].entry(u32::from_le_bytes(*w)).or_default() += 1;
        }
    }
}

fn le(b: &[u8], at: usize, n: usize) -> u64 {
    b.get(at..at + n).map_or(0, |s| s.iter().rev().fold(0, |v, &x| v << 8 | u64::from(x)))
}

/// The executable sections of an AArch64 ELF file.
fn elf(code: &mut Code, mut kind: usize, path: &str, data: &[u8]) {
    if !data.starts_with(b"\x7fELF\x02\x01") || le(data, 18, 2) != 183 {
        return;
    }
    if path.ends_with(".oat") || path.ends_with(".odex") {
        kind = OAT;
    } else if path.ends_with(".ko") {
        kind = MODULES;
    }
    let (at, size, count) = (le(data, 40, 8) as usize, le(data, 58, 2) as usize, le(data, 60, 2) as usize);
    let mut found = false;
    for s in (0..count).filter_map(|i| data.get(at + i * size..at + i * size + 64)) {
        // SHT_PROGBITS with SHF_EXECINSTR.
        if le(s, 4, 4) == 1 && le(s, 8, 8) & 4 != 0 {
            let (from, len) = (le(s, 24, 8) as usize, le(s, 32, 8) as usize);
            if let Some(text) = from.checked_add(len).and_then(|end| data.get(from..end)) {
                code.add(kind, text);
                found = true;
            }
        }
    }
    code.files[kind] += u64::from(found);
}

/// A file of an image: ELF itself, or an archive that holds some.
fn file(code: &mut Code, scratch: &Path, path: &str, data: &[u8]) -> Result<()> {
    if data.starts_with(b"\x7fELF") {
        elf(code, NATIVE, path, data);
        return Ok(());
    }
    let suffix = [".apex", ".capex", ".apk"].into_iter().find(|s| path.ends_with(s));
    let Some(suffix) = suffix else { return Ok(()) };
    let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name()?.to_string();
        let wanted = match suffix {
            ".apk" => name.starts_with("lib/arm64-v8a/"),
            _ => name == "apex_payload.img" || name == "original_apex",
        };
        if !wanted {
            continue;
        }
        let mut inner = Vec::new();
        entry.read_to_end(&mut inner)?;
        match name.as_str() {
            "original_apex" => file(code, scratch, "original.apex", &inner)?,
            "apex_payload.img" => {
                let image = scratch.join("apex_payload.img");
                File::create(&image)?.write_all(&inner)?;
                filesystem(code, scratch, &File::open(&image)?, 0, inner.len() as u64, path)?;
                std::fs::remove_file(&image)?;
            }
            _ => elf(code, APK, &name, &inner),
        }
    }
    Ok(())
}

enum Fs<'a> {
    Ext4(read::Reader<'a>),
    Erofs(erofs::Editor<'a>),
}

impl Fs<'_> {
    fn list(&self, path: &str) -> std::io::Result<Vec<String>> {
        match self {
            Fs::Ext4(r) => r.list(path),
            Fs::Erofs(e) => e.list(path),
        }
    }

    /// A regular file. Android's largest APKs are over what the ext4 reader takes by default.
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Fs::Erofs(e) => e.read(path),
            Fs::Ext4(r) => r.read_up_to(path, 1 << 31),
        }
    }
}

/// Every file of the filesystem at `base`. Those it can't read are printed.
fn filesystem(code: &mut Code, scratch: &Path, image: &File, base: u64, len: u64, name: &str) -> Result<()> {
    let fs = if erofs::is_erofs(image, base)? {
        Fs::Erofs(erofs::Editor::open(image, base, len, len..len)?)
    } else {
        Fs::Ext4(read::Reader::open(image, base, len)?)
    };
    let mut todo = vec![String::new()];
    while let Some(dir) = todo.pop() {
        let Ok(names) = fs.list(if dir.is_empty() { "/" } else { &dir }) else {
            continue;
        };
        for n in names {
            let path = format!("{dir}/{n}");
            if fs.list(&path).is_ok() {
                if n != "lost+found" {
                    todo.push(path);
                }
                continue;
            }
            match fs.read(&path) {
                Ok(data) => file(code, scratch, &path, &data)?,
                // Symbolic links, among others.
                Err(e) => eprintln!("skipped\t{name}\t{path}\t{e}"),
            }
        }
    }
    Ok(())
}

/// The partitions of a GPT disk image: (name, offset, length).
fn partitions(image: &mut File) -> Result<Vec<(String, u64, u64)>> {
    let mut head = vec![0; 34 * 512];
    image.seek(SeekFrom::Start(0))?;
    image.read_exact(&mut head)?;
    if head.get(512..520) != Some(b"EFI PART") {
        return Err("no GPT".into());
    }
    let (at, count, size) = (le(&head, 584, 8) as usize * 512, le(&head, 592, 4) as usize, le(&head, 596, 4) as usize);
    Ok((0..count)
        .filter_map(|i| head.get(at + i * size..at + (i + 1) * size))
        .filter(|e| e.iter().take(16).any(|&b| b != 0))
        .map(|e| {
            let (first, last) = (le(e, 32, 8), le(e, 40, 8));
            let units: Vec<u16> = e[56..128].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
            (String::from_utf16_lossy(&units), first * 512, (last + 1 - first) * 512)
        })
        .collect())
}

/// The logical partitions of a `super` partition at `base` (liblp's metadata).
fn logical(image: &mut File, base: u64) -> Result<Vec<(String, u64, u64)>> {
    let mut meta = vec![0; 65536];
    image.seek(SeekFrom::Start(base + 3 * 4096))?;
    image.read_exact(&mut meta)?;
    if le(&meta, 0, 4) != 0x414c_5030 {
        return Err("no LP metadata".into());
    }
    let header = le(&meta, 8, 4) as usize;
    let table =
        |i: usize| (header + le(&meta, 80 + 12 * i, 4) as usize, le(&meta, 84 + 12 * i, 4) as usize, le(&meta, 88 + 12 * i, 4) as usize);
    let (parts, extents) = (table(0), table(1));
    let mut out = Vec::new();
    for i in 0..parts.1 {
        let p = parts.0 + i * parts.2;
        let name = String::from_utf8_lossy(&meta[p..p + 36]).trim_end_matches('\0').to_string();
        let (first, count) = (le(&meta, p + 40, 4) as usize, le(&meta, p + 44, 4) as usize);
        match count {
            0 => {}
            1 => {
                let e = extents.0 + first * extents.2;
                out.push((name, base + le(&meta, e + 12, 8) * 512, le(&meta, e, 8) * 512));
            }
            _ => return Err(format!("{name} is in {count} extents").into()),
        }
    }
    Ok(out)
}

/// The kernel `Image` has no sections. Its code is the 64 KiB pieces that have both calls and
/// landing pads (`paciasp`, `autiasp`, `bti c`, `nop`); its data has none of the latter.
fn kernel(code: &mut Code, path: &Path) -> Result<()> {
    let mut image = Vec::new();
    flate2::read::GzDecoder::new(File::open(path)?).read_to_end(&mut image)?;
    for (i, piece) in image.chunks(0x10000).enumerate() {
        let (words, _) = piece.as_chunks::<4>();
        let count = |f: fn(u32) -> bool| words.iter().filter(|w| f(u32::from_le_bytes(**w))).count();
        let calls = count(|w| w >> 26 == 0x25);
        let pads = count(|w| matches!(w, 0xd503_233f | 0xd503_23bf | 0xd503_245f | 0xd503_201f));
        if calls >= 5 && pads >= 5 {
            eprintln!("kernel code\t{:#09x}", i * 0x10000);
            code.add(KERNEL, piece);
        }
    }
    code.files[KERNEL] += 1;
    Ok(())
}

/// The kernel modules of the ramdisk: LZ4's legacy frames around `newc` cpio archives.
fn ramdisk(code: &mut Code, path: &Path) -> Result<()> {
    let packed = std::fs::read(path)?;
    let (mut cpio, mut at) = (Vec::new(), 0);
    while at + 4 <= packed.len() {
        let size = le(&packed, at, 4) as usize;
        at += 4;
        if size == 0x184c_2102 || size == 0 {
            continue;
        }
        let block = packed.get(at..at + size).ok_or("a cut LZ4 block")?;
        let mut plain = vec![0; 8 << 20];
        let n = lz4_flex::block::decompress_into(block, &mut plain)?;
        cpio.extend_from_slice(&plain[..n]);
        at += size;
    }
    let mut at = 0;
    while let Some(head) = cpio.get(at..at + 110) {
        if !head.starts_with(b"07070") {
            at += 4;
            continue;
        }
        let field = |i: usize| usize::from_str_radix(std::str::from_utf8(&head[6 + 8 * i..14 + 8 * i]).unwrap_or("0"), 16).unwrap_or(0);
        let (size, name_len) = (field(6), field(11));
        let name = String::from_utf8_lossy(cpio.get(at + 110..at + 110 + name_len).ok_or("a cut name")?).into_owned();
        let data = (at + 110 + name_len).next_multiple_of(4);
        elf(code, MODULES, name.trim_end_matches('\0'), cpio.get(data..data + size).ok_or("a cut file")?);
        at = (data + size).next_multiple_of(4);
    }
    Ok(())
}

/// Reads the image in `dir` and writes `<kind>.words` to `out`.
pub fn run(dir: &Path, out: &Path) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let mut code = Code::default();
    kernel(&mut code, &dir.join("kernel-ranchu"))?;
    ramdisk(&mut code, &dir.join("ramdisk.img"))?;
    // vendor.img holds another copy of the `vendor` that `super` has: only the latter is counted.
    {
        let disk = "system.img";
        let mut image = File::open(dir.join(disk))?;
        for (name, base, len) in partitions(&mut image)? {
            let parts = match name.as_str() {
                "super" => logical(&mut image, base)?,
                "vbmeta" => continue,
                _ => vec![(name, base, len)],
            };
            for (name, base, len) in parts {
                eprintln!("reading\t{disk}\t{name}");
                filesystem(&mut code, out, &image, base, len, &name)?;
            }
        }
    }
    for (kind, words) in KINDS.iter().zip(&code.words) {
        let sorted: BTreeMap<_, _> = words.iter().collect();
        let mut bytes = Vec::with_capacity(sorted.len() * 12);
        for (word, count) in sorted {
            bytes.extend(word.to_le_bytes());
            bytes.extend(count.to_le_bytes());
        }
        std::fs::write(out.join(format!("{kind}.words")), bytes)?;
    }
    for (i, kind) in KINDS.iter().enumerate() {
        println!("{kind}\t{} files\t{} words\t{} distinct", code.files[i], code.words[i].values().sum::<u64>(), code.words[i].len());
    }
    Ok(())
}
