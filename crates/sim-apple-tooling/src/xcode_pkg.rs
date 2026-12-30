//! The CoreSimulator an Xcode installs (#3169). Modern Xcodes ship no CoreSimulator.framework in
//! the app: it is in `Contents/Resources/Packages/XcodeSystemResources.pkg`, which the first launch
//! installs. That pkg is a xar archive (a 28-byte header, a zlib-compressed XML table of contents,
//! then the heap); its `PackageInfo` lists each bundle it installs with its version. The parsing
//! is pure and runs on any host; [`core_simulator`] reads only the header, the table of contents
//! and `PackageInfo`, never the payload.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Where an Xcode app keeps the package its first launch installs, relative to the `.app`.
pub const SYSTEM_RESOURCES_PKG: &str = "Contents/Resources/Packages/XcodeSystemResources.pkg";

/// CoreSimulator's bundle identifier in `PackageInfo`.
const CORE_SIMULATOR_ID: &str = "com.apple.CoreSimulator";

/// A xar header's fixed part: magic, header size, version, the table of contents' compressed and
/// uncompressed lengths, the checksum algorithm.
pub const XAR_HEADER_LEN: usize = 28;

/// The most a table of contents or a `PackageInfo` may take, compressed or not (both are tens of
/// kilobytes in Xcode 26 and 27): a damaged length can't make doctor allocate gigabytes.
const MAX_XML: u64 = 16 << 20;

/// Where the table of contents is: its offset (the header's size), its compressed length, and its
/// uncompressed length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XarHeader {
    pub header_len: u64,
    pub toc_compressed: u64,
    pub toc_uncompressed: u64,
}

impl XarHeader {
    /// The heap's offset in the file: data offsets in the table of contents count from here.
    pub fn heap_start(&self) -> u64 {
        self.header_len.saturating_add(self.toc_compressed)
    }
}

/// A file's data in the heap: its offset from the heap's start, its stored length, and whether it
/// is zlib-compressed (`application/x-gzip`, which xar means as zlib) or stored as is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XarData {
    pub offset: u64,
    pub length: u64,
    pub zlib: bool,
}

/// A xar header (big-endian), or why it isn't one.
pub fn parse_header(b: &[u8]) -> Result<XarHeader, String> {
    if b.len() < XAR_HEADER_LEN || &b[..4] != b"xar!" {
        return Err("not a xar archive".into());
    }
    let u64_at = |i: usize| b[i..i + 8].iter().fold(0u64, |n, &x| n << 8 | u64::from(x));
    let header_len = u64::from(u16::from_be_bytes([b[4], b[5]]));
    if header_len < XAR_HEADER_LEN as u64 {
        return Err(format!("a xar header of {header_len} bytes is too short"));
    }
    let h = XarHeader { header_len, toc_compressed: u64_at(8), toc_uncompressed: u64_at(16) };
    if h.toc_compressed > MAX_XML || h.toc_uncompressed > MAX_XML {
        return Err(format!("a xar table of contents of {} bytes is too large", h.toc_uncompressed.max(h.toc_compressed)));
    }
    Ok(h)
}

/// Undoes zlib, to at most `limit` bytes.
pub fn inflate(data: &[u8], limit: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data).take(limit + 1).read_to_end(&mut out).map_err(|e| format!("can't inflate: {e}"))?;
    if out.len() as u64 > limit {
        return Err(format!("inflates to more than {limit} bytes"));
    }
    Ok(out)
}

/// The first child element of `n` named `tag`.
fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, tag: &str) -> Option<roxmltree::Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(tag))
}

/// The trimmed text of `n`'s first child named `tag`.
fn text(n: roxmltree::Node<'_, '_>, tag: &str) -> Option<String> {
    child(n, tag).and_then(|c| c.text()).map(|t| t.trim().to_owned())
}

/// The data of the top-level file `name` in a xar table of contents.
pub fn toc_entry(toc: &str, name: &str) -> Result<XarData, String> {
    let doc = roxmltree::Document::parse(toc).map_err(|e| format!("the table of contents isn't XML: {e}"))?;
    let toc_node = child(doc.root_element(), "toc").ok_or("no <toc>")?;
    let file = toc_node
        .children()
        .filter(|c| c.has_tag_name("file"))
        .find(|f| text(*f, "name").as_deref() == Some(name))
        .ok_or_else(|| format!("no {name} in the archive"))?;
    let data = child(file, "data").ok_or_else(|| format!("{name} has no data"))?;
    let num = |tag: &str| text(data, tag).and_then(|t| t.parse::<u64>().ok()).ok_or_else(|| format!("{name} has no readable <{tag}>"));
    let style = child(data, "encoding").and_then(|e| e.attribute("style")).unwrap_or("application/octet-stream");
    let zlib = match style {
        "application/octet-stream" => false,
        "application/x-gzip" => true,
        other => return Err(format!("{name} is encoded as {other}, which simee doesn't read")),
    };
    Ok(XarData { offset: num("offset")?, length: num("length")?, zlib })
}

/// The `CFBundleShortVersionString` (else `CFBundleVersion`) of the CoreSimulator framework a
/// `PackageInfo` installs. The `<upgrade-bundle>` entry with the same id carries no version and
/// is skipped.
pub fn package_info_core_simulator(xml: &str) -> Result<String, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("PackageInfo isn't XML: {e}"))?;
    doc.descendants()
        .filter(|n| n.has_tag_name("bundle") && n.attribute("id") == Some(CORE_SIMULATOR_ID))
        .filter(|n| n.attribute("path").is_some_and(|p| p.contains("CoreSimulator.framework")))
        .find_map(|n| n.attribute("CFBundleShortVersionString").or_else(|| n.attribute("CFBundleVersion")))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "PackageInfo lists no CoreSimulator framework version".into())
}

/// The `XcodeSystemResources.pkg` of the Xcode app at `app` (`/Applications/Xcode-27.2.0.app`).
pub fn system_resources_pkg(app: &Path) -> PathBuf {
    app.join(SYSTEM_RESOURCES_PKG)
}

/// The CoreSimulator version the Xcode app at `app` installs (`1174.21`), read from its
/// `XcodeSystemResources.pkg`, or why it couldn't be read.
pub fn core_simulator(app: &Path) -> Result<String, String> {
    let pkg = system_resources_pkg(app);
    let read = |f: &mut File, at: u64, len: u64| -> std::io::Result<Vec<u8>> {
        f.seek(SeekFrom::Start(at))?;
        let mut buf = Vec::new();
        f.take(len).read_to_end(&mut buf)?;
        Ok(buf)
    };
    let run = || -> Result<String, String> {
        let mut f = File::open(&pkg).map_err(|e| format!("can't open: {e}"))?;
        let header = parse_header(&read(&mut f, 0, XAR_HEADER_LEN as u64).map_err(|e| e.to_string())?)?;
        let toc = read(&mut f, header.header_len, header.toc_compressed).map_err(|e| e.to_string())?;
        let toc = inflate(&toc, header.toc_uncompressed)?;
        let entry = toc_entry(&String::from_utf8_lossy(&toc), "PackageInfo")?;
        if entry.length > MAX_XML {
            return Err(format!("PackageInfo's {} bytes are too many", entry.length));
        }
        let at = header.heap_start().checked_add(entry.offset).ok_or("PackageInfo's offset is past any file")?;
        let data = read(&mut f, at, entry.length).map_err(|e| e.to_string())?;
        if (data.len() as u64) < entry.length {
            return Err("PackageInfo runs past the end of the file".into());
        }
        let xml = if entry.zlib { inflate(&data, MAX_XML)? } else { data };
        package_info_core_simulator(&String::from_utf8_lossy(&xml))
    };
    run().map_err(|e| format!("{}: {e}", pkg.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::io::Write;

    /// The head of Xcode 27.2's `PackageInfo`, trimmed to the entries that matter.
    const PACKAGE_INFO: &str = r#"<pkg-info format-version="2" relocatable="true" overwrite-permissions="true" identifier="com.apple.pkg.XcodeSystemResources" version="27.2.0.0.1792721295" useHFSPlusCompression="true" auth="root">
    <payload installKBytes="243593" numberOfFiles="2108" />
    <upgrade-bundle>
        <bundle id="com.apple.CoreDevice" />
        <bundle id="com.apple.CoreSimulator" />
    </upgrade-bundle>
<bundle-version><bundle path="./Library/Developer/CoreSimulator/Profiles/DeviceTypes/Apple TV 4K.simdevicetype" id="com.apple.CoreSimulator.SimDeviceType.Apple-TV-4K-4K" CFBundleVersion="381.1" CFBundleShortVersionString="381.1" /><bundle path="./Library/Developer/PrivateFrameworks/CoreSimulator.framework/Versions/A" id="com.apple.CoreSimulator" CFBundleVersion="1174.21" CFBundleShortVersionString="1174.21" SourceVersion="1174021000000000" /></bundle-version>
</pkg-info>"#;

    /// A xar archive as Xcode's packages are laid out: header, zlib TOC, then the heap with
    /// `Payload` first and `PackageInfo` after it.
    fn xar(package_info: &[u8], zlib: bool) -> Vec<u8> {
        let payload = b"payload bytes";
        let stored = if zlib { deflate(package_info) } else { package_info.to_vec() };
        let style = if zlib { "application/x-gzip" } else { "application/octet-stream" };
        let toc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><xar><toc><checksum style="sha1"><offset>0</offset><size>20</size></checksum><file id="1"><name>Payload</name><data><length>{pl}</length><offset>20</offset><size>{pl}</size><encoding style="application/octet-stream"></encoding></data></file><file id="4"><name>PackageInfo</name><type>file</type><data><length>{len}</length><offset>{off}</offset><size>{size}</size><encoding style="{style}"></encoding></data></file></toc></xar>"#,
            pl = payload.len(),
            len = stored.len(),
            off = 20 + payload.len(),
            size = package_info.len(),
        );
        let ztoc = deflate(toc.as_bytes());
        let mut out = b"xar!".to_vec();
        out.extend_from_slice(&28u16.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(ztoc.len() as u64).to_be_bytes());
        out.extend_from_slice(&(toc.len() as u64).to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&ztoc);
        out.extend_from_slice(&[0u8; 20]);
        out.extend_from_slice(payload);
        out.extend_from_slice(&stored);
        out
    }

    fn deflate(b: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(b).unwrap();
        z.finish().unwrap()
    }

    /// A fake Xcode app holding `pkg` at the real layout.
    fn app_with(pkg: &[u8], tag: &str) -> PathBuf {
        let app = std::env::temp_dir().join(format!("simee-xcode-pkg-{tag}-{}", std::process::id())).join("Xcode.app");
        let path = system_resources_pkg(&app);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, pkg).unwrap();
        app
    }

    #[test]
    fn a_heap_past_any_file_saturates_instead_of_wrapping() {
        let h = XarHeader { header_len: u64::MAX - 1, toc_compressed: 5, toc_uncompressed: 0 };
        assert_eq!(h.heap_start(), u64::MAX);
        assert!(h.heap_start().checked_add(1).is_none());
    }

    #[test]
    fn package_info_gives_the_frameworks_version_not_the_upgrade_entry_or_a_device_type() {
        assert_eq!(package_info_core_simulator(PACKAGE_INFO).as_deref(), Ok("1174.21"));
        let only_upgrade = r#"<pkg-info><upgrade-bundle><bundle id="com.apple.CoreSimulator" /></upgrade-bundle></pkg-info>"#;
        assert!(package_info_core_simulator(only_upgrade).unwrap_err().contains("no CoreSimulator"));
        let bundle_version_only = r#"<pkg-info><bundle-version><bundle path="./Library/Developer/PrivateFrameworks/CoreSimulator.framework/Versions/A" id="com.apple.CoreSimulator" CFBundleVersion="1051.55" /></bundle-version></pkg-info>"#;
        assert_eq!(package_info_core_simulator(bundle_version_only).as_deref(), Ok("1051.55"));
        assert!(package_info_core_simulator("not xml <").is_err());
    }

    #[test]
    fn the_header_is_checked_and_bounded() {
        let pkg = xar(PACKAGE_INFO.as_bytes(), false);
        let h = parse_header(&pkg).unwrap();
        assert_eq!(h.header_len, 28);
        assert_eq!(h.heap_start(), 28 + h.toc_compressed);
        assert!(parse_header(b"PK\x03\x04").unwrap_err().contains("not a xar"));
        let mut huge = pkg[..28].to_vec();
        huge[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(parse_header(&huge).unwrap_err().contains("too large"));
        let mut short = pkg[..28].to_vec();
        short[4..6].copy_from_slice(&4u16.to_be_bytes());
        assert!(parse_header(&short).unwrap_err().contains("too short"));
    }

    #[test]
    fn the_toc_names_package_infos_place_and_encoding() {
        let toc = r#"<xar><toc><file id="1"><name>Payload</name><data><length>9</length><offset>20</offset></data></file><file id="4"><name>PackageInfo</name><data><length>54250</length><offset>101435676</offset><size>54250</size><encoding style="application/octet-stream"></encoding></data></file></toc></xar>"#;
        assert_eq!(toc_entry(toc, "PackageInfo"), Ok(XarData { offset: 101_435_676, length: 54_250, zlib: false }));
        assert!(toc_entry(toc, "Bom").unwrap_err().contains("no Bom"));
        let bzip = toc.replace("application/octet-stream", "application/x-bzip2");
        assert!(toc_entry(&bzip, "PackageInfo").unwrap_err().contains("x-bzip2"));
    }

    #[test]
    fn the_version_is_read_from_the_pkg_at_xcodes_layout_stored_or_compressed() {
        for zlib in [false, true] {
            let app = app_with(&xar(PACKAGE_INFO.as_bytes(), zlib), if zlib { "z" } else { "s" });
            assert_eq!(core_simulator(&app).as_deref(), Ok("1174.21"), "zlib: {zlib}");
            std::fs::remove_dir_all(app.parent().unwrap()).unwrap();
        }
        let missing = std::env::temp_dir().join("simee-no-such-xcode.app");
        let err = core_simulator(&missing).unwrap_err();
        assert!(err.contains("XcodeSystemResources.pkg") && err.contains("can't open"), "{err}");
        let app = app_with(&xar(PACKAGE_INFO.as_bytes(), false)[..200], "cut");
        assert!(core_simulator(&app).is_err(), "a truncated pkg is an error, not a version");
        std::fs::remove_dir_all(app.parent().unwrap()).unwrap();
    }

    /// Every Xcode installed under /Applications whose pkg exists gives a numeric version: dotted
    /// (`1174.21`) or a bare build number (Xcode 26.0.1 installs CoreSimulator `1048`, #4340).
    #[cfg(target_os = "macos")]
    #[test]
    fn installed_xcodes_pkgs_give_a_numeric_version() {
        let apps: Vec<PathBuf> = std::fs::read_dir("/Applications")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|x| x == "app") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("Xcode"))
            })
            .filter(|p| system_resources_pkg(p).is_file())
            .collect();
        if apps.is_empty() {
            eprintln!("no Xcode with {SYSTEM_RESOURCES_PKG} under /Applications: nothing to read");
        }
        for app in apps {
            let v = core_simulator(&app).unwrap_or_else(|e| panic!("{}: {e}", app.display()));
            assert!(v.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())), "{}: {v}", app.display());
        }
    }
}
