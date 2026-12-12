//! What `build.rs` embeds in `simee-desktop.exe` (#2011), proved two ways. The build script's
//! fields and the manifest are read as data on every host (a Mac can't link a Windows exe, but it
//! can see a lost line). On Windows the built exe's `.rsrc` section is parsed and must hold the
//! icon, the VERSIONINFO and the manifest. The PE reader is a few dozen lines, tested against a
//! synthetic image on every host, because the workspace has no PE crate and gains none for a test.

const BUILD_RS: &str = include_str!("../build.rs");
const MANIFEST: &str = include_str!("../windows/simee.manifest");

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const RT_MANIFEST: u32 = 24;

#[test]
fn build_rs_sets_the_version_info_the_issue_names() {
    for needle in [
        ".set(\"ProductName\", \"simee\")",
        ".set(\"FileDescription\", \"simee desktop",
        ".set(\"InternalName\", \"simee-desktop\")",
        ".set(\"OriginalFilename\", \"simee-desktop.exe\")",
        ".set(\"ProductVersion\", &version)",
        ".set(\"FileVersion\", &version)",
        ".set(\"LegalCopyright\", \"Copyright",
        "env::var(\"CARGO_PKG_VERSION\")",
        ".set_icon(\"../assets/brand/windows/simee.ico\")",
        ".set_manifest_file(\"windows/simee.manifest\")",
        "CARGO_CFG_TARGET_OS",
    ] {
        assert!(BUILD_RS.contains(needle), "build.rs lost {needle}");
    }
}

#[test]
fn the_manifest_is_per_monitor_v2_with_a_fallback() {
    assert!(MANIFEST.contains("<dpiAwareness xmlns=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\">PerMonitorV2"));
    assert!(MANIFEST.contains(">true/pm</dpiAware>"), "the Windows 10 1607 and older fallback");
    assert!(MANIFEST.contains("{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"), "Windows 10/11 supportedOS");
    assert!(MANIFEST.contains("Microsoft.Windows.Common-Controls") && MANIFEST.contains("version=\"6.0.0.0\""));
}

/// The resources of a PE image: `(type id, data)` for every leaf of the resource tree.
fn pe_resources(pe: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let u16_at = |o: usize| u16::from_le_bytes(pe[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(pe[o..o + 4].try_into().unwrap()) as usize;
    assert_eq!(&pe[..2], b"MZ");
    let nt = u32_at(0x3c);
    assert_eq!(&pe[nt..nt + 4], b"PE\0\0");
    let sections = u16_at(nt + 6);
    let opt = nt + 24;
    let dirs = opt + if u16_at(opt) == 0x20b { 112 } else { 96 };
    let rsrc_rva = u32_at(dirs + 2 * 8);
    assert!(rsrc_rva != 0, "no resource directory");
    let table = opt + u16_at(nt + 20);
    let to_file = |rva: usize| {
        (0..sections)
            .map(|i| table + i * 40)
            .find_map(|s| {
                let (va, raw_size, raw) = (u32_at(s + 12), u32_at(s + 16), u32_at(s + 20));
                (va..va + raw_size).contains(&rva).then(|| rva - va + raw)
            })
            .expect("an RVA in no section")
    };
    let root = to_file(rsrc_rva);
    // An entry's high bit marks a subdirectory; the offset is from the resource root.
    let entries = |dir: usize| {
        let n = u16_at(dir + 12) + u16_at(dir + 14);
        (0..n).map(|i| (u32_at(dir + 16 + i * 8) as u32, u32_at(dir + 20 + i * 8))).collect::<Vec<_>>()
    };
    let mut out = Vec::new();
    for (ty, off) in entries(root) {
        let mut stack = vec![off];
        while let Some(off) = stack.pop() {
            if off & 0x8000_0000 != 0 {
                let dir = root + (off & 0x7fff_ffff);
                stack.extend(entries(dir).into_iter().map(|(_, o)| o));
            } else {
                let data = root + off;
                let (rva, size) = (u32_at(data), u32_at(data + 4));
                let start = to_file(rva);
                out.push((ty, pe[start..start + size].to_vec()));
            }
        }
    }
    out
}

fn of_type(res: &[(u32, Vec<u8>)], ty: u32) -> Vec<&Vec<u8>> {
    res.iter().filter(|(t, _)| *t == ty).map(|(_, d)| d).collect()
}

#[cfg(windows)]
fn utf16(data: &[u8]) -> String {
    String::from_utf16_lossy(&data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>())
}

/// A minimal PE32+ with a `.rsrc` of type -> name -> language -> data, one leaf per type.
fn synthetic_pe(leaves: &[(u32, &[u8])]) -> Vec<u8> {
    const VA: u32 = 0x1000;
    const RAW: usize = 0x200;
    let n = leaves.len();
    let mut rsrc = vec![0u8; 16 + 8 * n]; // root: one entry per type
    let put32 = |b: &mut Vec<u8>, o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    rsrc[14..16].copy_from_slice(&(n as u16).to_le_bytes());
    let mut payloads = Vec::new();
    for (i, (ty, data)) in leaves.iter().enumerate() {
        let name_dir = rsrc.len();
        put32(&mut rsrc, 16 + i * 8, *ty);
        put32(&mut rsrc, 20 + i * 8, 0x8000_0000 | name_dir as u32);
        // name dir -> lang dir -> data entry, each with one id entry
        let lang_dir = name_dir + 24;
        let entry = lang_dir + 24;
        rsrc.resize(entry + 16, 0);
        rsrc[name_dir + 14..name_dir + 16].copy_from_slice(&1u16.to_le_bytes());
        put32(&mut rsrc, name_dir + 16, 1);
        put32(&mut rsrc, name_dir + 20, 0x8000_0000 | lang_dir as u32);
        rsrc[lang_dir + 14..lang_dir + 16].copy_from_slice(&1u16.to_le_bytes());
        put32(&mut rsrc, lang_dir + 16, 0x409);
        put32(&mut rsrc, lang_dir + 20, entry as u32);
        payloads.push((entry, data));
    }
    for (entry, data) in payloads {
        let at = rsrc.len();
        rsrc.extend_from_slice(data);
        put32(&mut rsrc, entry, VA + at as u32);
        put32(&mut rsrc, entry + 4, data.len() as u32);
    }
    let mut pe = vec![0u8; RAW];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // one section
    pe[0x94..0x96].copy_from_slice(&240u16.to_le_bytes()); // optional header size
    pe[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
    let dir = 0x98 + 112 + 2 * 8;
    pe[dir..dir + 4].copy_from_slice(&VA.to_le_bytes());
    let section = 0x98 + 240;
    pe[section + 12..section + 16].copy_from_slice(&VA.to_le_bytes());
    pe[section + 16..section + 20].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    pe[section + 20..section + 24].copy_from_slice(&(RAW as u32).to_le_bytes());
    pe.extend_from_slice(&rsrc);
    pe
}

#[test]
fn the_pe_reader_finds_every_resource_type() {
    let pe = synthetic_pe(&[(RT_ICON, b"icon-bytes"), (RT_VERSION, b"v"), (RT_MANIFEST, b"<assembly/>")]);
    let res = pe_resources(&pe);
    assert_eq!(of_type(&res, RT_ICON), [&b"icon-bytes".to_vec()]);
    assert_eq!(of_type(&res, RT_VERSION), [&b"v".to_vec()]);
    assert_eq!(of_type(&res, RT_MANIFEST), [&b"<assembly/>".to_vec()]);
    assert!(of_type(&res, RT_GROUP_ICON).is_empty());
}

#[cfg(windows)]
#[test]
fn the_built_exe_carries_its_icon_version_and_manifest() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_simee-desktop")).unwrap();
    let res = pe_resources(&exe);
    assert!(!of_type(&res, RT_GROUP_ICON).is_empty(), "no icon group");
    assert!(of_type(&res, RT_ICON).len() >= 8, "the .ico's sizes");
    let version = of_type(&res, RT_VERSION);
    assert_eq!(version.len(), 1, "one VERSIONINFO");
    let info = utf16(version[0]);
    for needle in
        ["ProductName", "simee", "FileDescription", "simee desktop", "OriginalFilename", "simee-desktop.exe", env!("CARGO_PKG_VERSION")]
    {
        assert!(info.contains(needle), "VERSIONINFO lost {needle}");
    }
    let manifest = of_type(&res, RT_MANIFEST);
    assert_eq!(manifest.len(), 1, "one manifest");
    let manifest = String::from_utf8_lossy(manifest[0]);
    for needle in ["PerMonitorV2", "true/pm", "Microsoft.Windows.Common-Controls", "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"] {
        assert!(manifest.contains(needle), "embedded manifest lost {needle}");
    }
}
