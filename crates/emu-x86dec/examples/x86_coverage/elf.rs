//! Static counts: the instructions in an ELF file's code, whether or not they ever run.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::io;

use simee_emu_x86dec::{Feature, Mode, Model, decode};

use crate::qemu_log::form_name;

/// An address and the bytes there.
type Section<'a> = (u64, &'a [u8]);

/// The sections an instruction can run from, and the size of the code in them.
fn code(file: &[u8]) -> Option<(Mode, Vec<Section<'_>>)> {
    let wide = match file.get(..5)? {
        [0x7f, b'E', b'L', b'F', 2] => true,
        [0x7f, b'E', b'L', b'F', 1] => false,
        _ => return None,
    };
    let half = |at: usize| Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?));
    let word = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let addr = |at: usize| if wide { Some(u64::from_le_bytes(file.get(at..at + 8)?.try_into().ok()?)) } else { word(at).map(u64::from) };
    // x86-64 or i386, whose section headers are laid out for their address size.
    let mode = match half(18)? {
        62 => Mode::Bits64,
        3 => Mode::Bits32,
        _ => return None,
    };
    let (table, size, count) = if wide { (addr(40)?, half(58)?, half(60)?) } else { (addr(32)?, half(46)?, half(48)?) };
    let w = if wide { 8 } else { 4 };
    let mut out = Vec::new();
    for n in 0..usize::from(count) {
        let at = usize::try_from(table).ok()?.checked_add(n * usize::from(size))?;
        let (kind, flags) = (word(at + 4)?, addr(at + 8)?);
        // SHF_EXECINSTR, and not NOBITS: with bytes in the file.
        if flags & 4 != 0 && kind != 8 {
            let (address, offset, len) = (addr(at + 8 + w)?, addr(at + 8 + 2 * w)?, addr(at + 8 + 3 * w)?);
            let start = usize::try_from(offset).ok()?;
            out.push((address, file.get(start..start.checked_add(usize::try_from(len).ok()?)?)?));
        }
    }
    Some((mode, out))
}

/// Counts the forms in `files`, and names the ones that hold AVX code with what they test for it.
pub fn count(files: &[&str]) -> io::Result<String> {
    let mut forms: BTreeMap<String, u64> = BTreeMap::new();
    let mut out = String::from(
        "# STATIC counts: instructions in the files, not executions\n# file\tinstructions\tnot decoded\tAVX\tof them 256-bit\tcpuid\tnames that test for AVX\tfirst AVX\n",
    );
    for path in files {
        let file = std::fs::read(path)?;
        let Some((mode, sections)) = code(&file) else { continue };
        let (mut n, mut bad, mut avx, mut wide, mut cpuid) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut first = Vec::new();
        for (address, bytes) in sections {
            let mut at = 0;
            while at < bytes.len() {
                let Ok(i) = decode(&Model::EVERY, mode, &bytes[at..], address.wrapping_add(at as u64)) else {
                    bad += 1;
                    at += 1;
                    continue;
                };
                at += i.len();
                n += 1;
                let name = form_name(&i);
                if name.starts_with("VEX_") {
                    // BMI's integer instructions are VEX-encoded too, but need no YMM state.
                    if i.form().cpuid_features().iter().any(|f| !matches!(f, Feature::BMI1 | Feature::BMI2)) {
                        avx += 1;
                        wide += u64::from(name.contains("ymm"));
                        if first.len() < 3 {
                            first.push(format!("{:#x} {name}", i.pc()));
                        }
                    }
                }
                cpuid += u64::from(name == "Cpuid");
                *forms.entry(name).or_default() += 1;
            }
        }
        let has = |name: &str| file.windows(name.len()).any(|w| w == name.as_bytes());
        let tests: Vec<&str> =
            ["__cpu_model", "__cpu_indicator_init", "OPENSSL_ia32cap", "android_getCpuFeatures", "cpuinfo_", "getauxval", "/proc/cpuinfo"]
                .into_iter()
                .filter(|t| avx > 0 && has(t))
                .collect();
        let _ = writeln!(out, "# {path}\t{n}\t{bad}\t{avx}\t{wide}\t{cpuid}\t{}\t{}", tests.join(","), first.join("; "));
    }
    out.push_str("form\tstatic\n");
    let mut forms: Vec<_> = forms.into_iter().collect();
    forms.sort_by_key(|(form, n)| (std::cmp::Reverse(*n), form.clone()));
    for (form, n) in forms {
        let _ = writeln!(out, "{form}\t{n}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 64-bit ELF of one executable section holding `text`.
    fn elf(text: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8; 64 + 64];
        f[..5].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2]);
        f[18] = 62;
        f[40] = 64;
        f[58] = 64;
        f[60] = 1;
        f[64 + 4] = 1;
        f[64 + 8] = 6;
        f[64 + 16..64 + 24].copy_from_slice(&0x1000u64.to_le_bytes());
        f[64 + 24] = 128;
        f[64 + 32..64 + 40].copy_from_slice(&(text.len() as u64).to_le_bytes());
        f.extend_from_slice(text);
        f
    }

    #[test]
    fn finds_the_code() {
        let f = elf(&[0x0f, 0xa2, 0xc5, 0xfd, 0x6f, 0x07, 0xc3]);
        let (mode, sections) = code(&f).expect("an ELF");
        assert_eq!((mode, sections.len(), sections[0].0), (Mode::Bits64, 1, 0x1000));
        assert_eq!(sections[0].1.len(), 7);
        assert!(code(b"\x7fELF").is_none());
        assert!(code(&f[..100]).is_none());
    }
}
