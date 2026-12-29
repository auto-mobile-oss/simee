//! `add_files` (#3047): documents (PDF, text, Office files, archives) from host files put where a
//! device's system file picker and Files app see them. What is decided before any device is
//! touched lives here: which files are documents (by extension and by their first bytes, which
//! must agree), each one's MIME type, the location's directory on each platform, the names a file
//! keeps there, and the in-device URI of an iOS file. Android's media scan and media store read are
//! `media`'s, shared with `add_media`. No I/O.

use crate::media::extension;

/// How many bytes of a file [`classify`] looks at: a tar's `ustar` magic is at byte 257.
pub const HEAD_BYTES: usize = 512;

/// At most this many files in one call.
pub const MAX_FILES: usize = 100;

/// The iOS app group container that holds the Files app's "On My iPhone" (the local File
/// Provider's storage), found at runtime by its container metadata.
pub const IOS_LOCAL_STORAGE_GROUP: &str = "group.com.apple.FileProvider.LocalStorage";

/// The directory inside [`IOS_LOCAL_STORAGE_GROUP`]'s container that is "On My iPhone".
pub const IOS_STORAGE_DIR: &str = "File Provider Storage";

/// What a file's first bytes can say: the family a document's container belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Pdf,
    /// UTF-8 (or UTF-16 with its byte order mark) with no NUL.
    Text,
    Rtf,
    /// A zip archive: OOXML (docx, xlsx, pptx), OpenDocument and EPUB are zips too.
    Zip,
    /// The OLE compound file of the older Office formats (doc, xls, ppt).
    Ole,
    Gzip,
    Tar,
    SevenZip,
}

impl Container {
    fn name(self) -> &'static str {
        match self {
            Container::Pdf => "a PDF",
            Container::Text => "text",
            Container::Rtf => "RTF",
            Container::Zip => "a zip archive",
            Container::Ole => "an OLE compound file (an older Office document)",
            Container::Gzip => "gzip data",
            Container::Tar => "a tar archive",
            Container::SevenZip => "a 7z archive",
        }
    }
}

/// A document format, as its extension names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pdf,
    Text,
    Markdown,
    Csv,
    Json,
    Xml,
    Html,
    Rtf,
    Docx,
    Xlsx,
    Pptx,
    Doc,
    Xls,
    Ppt,
    Odt,
    Ods,
    Odp,
    Epub,
    Zip,
    Gzip,
    Tar,
    SevenZip,
}

/// Every extension [`Format::from_extension`] knows, for the error that lists them.
const EXTENSIONS: &str = ".pdf, .txt, .text, .log, .md, .markdown, .csv, .json, .xml, .html, .htm, .rtf, .docx, .xlsx, .pptx, .doc, \
                          .xls, .ppt, .odt, .ods, .odp, .epub, .zip, .gz, .tgz, .tar, .7z";

impl Format {
    /// The format a file extension names (any case), if it is a document this module knows.
    pub fn from_extension(ext: &str) -> Option<Format> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "pdf" => Format::Pdf,
            "txt" | "text" | "log" => Format::Text,
            "md" | "markdown" => Format::Markdown,
            "csv" => Format::Csv,
            "json" => Format::Json,
            "xml" => Format::Xml,
            "html" | "htm" => Format::Html,
            "rtf" => Format::Rtf,
            "docx" => Format::Docx,
            "xlsx" => Format::Xlsx,
            "pptx" => Format::Pptx,
            "doc" => Format::Doc,
            "xls" => Format::Xls,
            "ppt" => Format::Ppt,
            "odt" => Format::Odt,
            "ods" => Format::Ods,
            "odp" => Format::Odp,
            "epub" => Format::Epub,
            "zip" => Format::Zip,
            "gz" | "tgz" => Format::Gzip,
            "tar" => Format::Tar,
            "7z" => Format::SevenZip,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Format::Pdf => "pdf",
            Format::Text => "text",
            Format::Markdown => "markdown",
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Xml => "xml",
            Format::Html => "html",
            Format::Rtf => "rtf",
            Format::Docx => "docx",
            Format::Xlsx => "xlsx",
            Format::Pptx => "pptx",
            Format::Doc => "doc",
            Format::Xls => "xls",
            Format::Ppt => "ppt",
            Format::Odt => "odt",
            Format::Ods => "ods",
            Format::Odp => "odp",
            Format::Epub => "epub",
            Format::Zip => "zip",
            Format::Gzip => "gzip",
            Format::Tar => "tar",
            Format::SevenZip => "7z",
        }
    }

    /// The MIME type pickers filter on (Android's MediaStore derives the same from the extension).
    pub fn mime(self) -> &'static str {
        match self {
            Format::Pdf => "application/pdf",
            Format::Text => "text/plain",
            Format::Markdown => "text/markdown",
            Format::Csv => "text/csv",
            Format::Json => "application/json",
            Format::Xml => "text/xml",
            Format::Html => "text/html",
            Format::Rtf => "application/rtf",
            Format::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Format::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Format::Pptx => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            Format::Doc => "application/msword",
            Format::Xls => "application/vnd.ms-excel",
            Format::Ppt => "application/vnd.ms-powerpoint",
            Format::Odt => "application/vnd.oasis.opendocument.text",
            Format::Ods => "application/vnd.oasis.opendocument.spreadsheet",
            Format::Odp => "application/vnd.oasis.opendocument.presentation",
            Format::Epub => "application/epub+zip",
            Format::Zip => "application/zip",
            Format::Gzip => "application/gzip",
            Format::Tar => "application/x-tar",
            Format::SevenZip => "application/x-7z-compressed",
        }
    }

    /// The container this format's bytes must be.
    pub fn container(self) -> Container {
        match self {
            Format::Pdf => Container::Pdf,
            Format::Text | Format::Markdown | Format::Csv | Format::Json | Format::Xml | Format::Html => Container::Text,
            Format::Rtf => Container::Rtf,
            Format::Docx | Format::Xlsx | Format::Pptx | Format::Odt | Format::Ods | Format::Odp | Format::Epub | Format::Zip => {
                Container::Zip
            }
            Format::Doc | Format::Xls | Format::Ppt => Container::Ole,
            Format::Gzip => Container::Gzip,
            Format::Tar => Container::Tar,
            Format::SevenZip => Container::SevenZip,
        }
    }
}

/// The container a file's first bytes say, if they are one this module knows. Text is what is
/// left: bytes no magic number claims that read as text.
pub fn sniff(head: &[u8]) -> Option<Container> {
    let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
    if at(0, b"%PDF-") {
        return Some(Container::Pdf);
    }
    if at(0, b"{\\rtf") {
        return Some(Container::Rtf);
    }
    // A local file header, or an empty archive's end record.
    if at(0, b"PK\x03\x04") || at(0, b"PK\x05\x06") {
        return Some(Container::Zip);
    }
    if at(0, &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return Some(Container::Ole);
    }
    if at(0, &[0x1F, 0x8B]) {
        return Some(Container::Gzip);
    }
    if at(0, &[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]) {
        return Some(Container::SevenZip);
    }
    if at(257, b"ustar") {
        return Some(Container::Tar);
    }
    is_text(head).then_some(Container::Text)
}

/// Whether `head` (a file's first bytes, maybe cut mid-character) reads as text: UTF-16 with its
/// byte order mark, UTF-8, or a legacy 8-bit encoding (Windows-1252, Latin-1: a CSV saved by Excel),
/// with no NUL and no control character but tab, newline, carriage return, form feed and escape
/// (a log's color codes). Bytes that are not UTF-8 must still be mostly printable ASCII, so a
/// binary file's first bytes are not text. An empty file is text.
fn is_text(head: &[u8]) -> bool {
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        return true;
    }
    let allowed = |b: u8| b >= 0x20 || matches!(b, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b);
    if head.iter().any(|&b| !allowed(b) || b == 0x7f) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        // Cut in the middle of a character at the end of the head: the rest is valid.
        Err(e) if e.error_len().is_none() => true,
        // Not UTF-8: an 8-bit encoding when most of it is printable ASCII.
        Err(_) => {
            let ascii = head.iter().filter(|&&b| (0x20..0x7f).contains(&b) || b.is_ascii_whitespace()).count();
            ascii * 10 >= head.len() * 7
        }
    }
}

/// What the file `name` (its file name) with first bytes `head` is: its extension must name a
/// document, and its bytes must be that document's container.
pub fn classify(name: &str, head: &[u8]) -> Result<Format, String> {
    let ext = extension(name);
    let Some(named) = ext.and_then(Format::from_extension) else {
        if ext.and_then(crate::media::Format::from_extension).is_some() {
            return Err(format!("`{name}` is a photo or video: add it with `add_media`, which puts it in the photo library"));
        }
        return Err(format!("`{name}` isn't named as a document simee adds ({EXTENSIONS})"));
    };
    let want = named.container();
    let read = sniff(head);
    // A text format is any text: a CSV that happens to start with `PK` is not a zip.
    if want == Container::Text && is_text(head) {
        return Ok(named);
    }
    match read {
        Some(c) if c == want => Ok(named),
        Some(c) => Err(format!("`{name}` is named as {}, but its bytes are {}", want.name(), c.name())),
        None => Err(format!("`{name}` is named as {}, but its bytes aren't a document format simee knows", want.name())),
    }
}

/// The format name and MIME type of the file `name` with first bytes `head`, for a place that takes
/// any file (#5589): a document or a photo or video whose bytes must be what its name says, or
/// `other` for a name that says neither.
pub fn classify_any(name: &str, head: &[u8]) -> Result<(&'static str, &'static str), String> {
    let ext = extension(name);
    if ext.and_then(Format::from_extension).is_some() {
        return classify(name, head).map(|f| (f.name(), f.mime()));
    }
    if ext.and_then(crate::media::Format::from_extension).is_some() {
        return crate::media::classify(name, head).map(|m| (m.format.name(), m.format.mime()));
    }
    Ok(("other", "application/octet-stream"))
}

/// Where a call puts its files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    /// Android's `/sdcard/Download`; on iOS the `Downloads` folder of "On My iPhone".
    Downloads,
    /// Android's `/sdcard/Documents`; on iOS "On My iPhone" itself.
    Documents,
}

impl Location {
    /// `location`'s value, `downloads` when it is absent.
    pub fn parse(location: Option<&str>) -> Result<Location, String> {
        match location {
            None | Some("downloads") => Ok(Location::Downloads),
            Some("documents") => Ok(Location::Documents),
            Some(other) => Err(format!("location must be `downloads` or `documents`, not `{other}`")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Location::Downloads => "downloads",
            Location::Documents => "documents",
        }
    }

    /// The directory on an Android device: shared storage's public `Download` or `Documents`,
    /// which the Storage Access Framework's picker lists from MediaStore.
    pub fn android_dir(self) -> &'static str {
        match self {
            Location::Downloads => "/sdcard/Download",
            Location::Documents => "/sdcard/Documents",
        }
    }

    /// The directory under [`IOS_STORAGE_DIR`] ("On My iPhone"), `/`-separated; empty for its root.
    pub fn ios_subdir(self) -> &'static str {
        match self {
            Location::Downloads => "Downloads",
            Location::Documents => "",
        }
    }
}

/// The name an iOS file keeps: the host file's own (the Files app shows it), without the leading
/// dots that would hide it, and `document` when nothing is left.
pub fn ios_name(name: &str) -> String {
    let kept = name.trim_start_matches('.');
    if kept.is_empty() || kept.contains('/') { "document".to_owned() } else { kept.to_owned() }
}

/// A `file://` URI for the absolute path `path`, each byte outside RFC 3986's unreserved set and
/// `/` percent-encoded ("File Provider Storage" has spaces).
pub fn file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_head() -> Vec<u8> {
        let mut v = vec![0u8; HEAD_BYTES];
        v[..5].copy_from_slice(b"a.txt");
        v[257..262].copy_from_slice(b"ustar");
        v
    }

    #[test]
    fn any_file_is_taken_but_not_one_whose_bytes_deny_its_name() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0];
        let mp4 = b"\0\0\0\x18ftypisom\0\0\x02\0";
        assert_eq!(classify_any("a.JPG", &jpeg), Ok(("jpeg", "image/jpeg")));
        assert_eq!(classify_any("a.mp4", mp4), Ok(("mp4", "video/mp4")));
        assert_eq!(classify_any("a.pdf", b"%PDF-1.7"), Ok(("pdf", "application/pdf")));
        for name in ["a.sketch", "Makefile", ".hidden"] {
            assert_eq!(classify_any(name, &[1, 2, 3]), Ok(("other", "application/octet-stream")), "{name}");
        }
        assert!(classify_any("a.jpg", mp4).expect_err("a video").contains("bytes are an MP4 video"));
        assert!(classify_any("a.png", b"hello").expect_err("text").contains("a.png"));
        assert!(classify_any("a.pdf", &jpeg).expect_err("a photo").contains("a PDF"));
        // Without the option a photo is still `add_media`'s.
        assert!(classify("a.jpg", &jpeg).expect_err("a photo").contains("`add_media`"));
    }

    #[test]
    fn bytes_name_the_container() {
        let cases: &[(Vec<u8>, Container)] = &[
            (b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec(), Container::Pdf),
            (b"{\\rtf1\\ansi hello}".to_vec(), Container::Rtf),
            (b"PK\x03\x04\x14\0\x06\0\x08\0".to_vec(), Container::Zip),
            (b"PK\x05\x06\0\0\0\0".to_vec(), Container::Zip),
            (vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0], Container::Ole),
            (vec![0x1F, 0x8B, 0x08, 0, 0, 0], Container::Gzip),
            (vec![b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C, 0, 4], Container::SevenZip),
            (tar_head(), Container::Tar),
            (b"hello, world\n".to_vec(), Container::Text),
            ("r\u{e9}sum\u{e9}, na\u{ef}ve\tok\r\n".as_bytes().to_vec(), Container::Text),
            (b"\xFF\xFEh\0i\0".to_vec(), Container::Text),
            (Vec::new(), Container::Text),
        ];
        for (head, want) in cases {
            assert_eq!(sniff(head), Some(*want), "{want:?}");
        }
        for head in [&[0xFF, 0xD8, 0xFF, 0xE0][..], b"abc\0def", b"\x89PNG\r\n\x1a\n", b"\x01\x02\x03"] {
            assert_eq!(sniff(head), None, "{head:?}");
        }
    }

    #[test]
    fn text_cut_mid_character_is_still_text() {
        let s = "na\u{ef}ve".as_bytes();
        assert_eq!(sniff(&s[..s.len() - 2]), Some(Container::Text));
        // Not UTF-8 but mostly ASCII: an 8-bit encoding (here Latin-1 "abÃ(cd"), still text.
        assert_eq!(sniff(b"ab\xC3(cd"), Some(Container::Text));
    }

    #[test]
    fn legacy_encodings_and_color_codes_are_text() {
        // Windows-1252, as Excel saves a CSV: "café;naïve" with 0xE9 and 0xEF.
        assert_eq!(classify("prices.csv", b"name;price\r\ncaf\xE9;3\r\nna\xEFve;4\r\n"), Ok(Format::Csv));
        // A log with ANSI color codes.
        assert_eq!(classify("build.log", b"\x1b[32mok\x1b[0m test a\n"), Ok(Format::Text));
        // Binary named as text is still refused: mostly non-ASCII, or control bytes, or NUL.
        for head in [&[0xFF, 0xD8, 0xFF, 0xE0, 0x10, 0x4A][..], b"\x01\x02\x03", b"abc\0def", b"\x89PNG\r\n\x1a\n"] {
            assert!(classify("notes.txt", head).is_err(), "{head:?}");
        }
    }

    #[test]
    fn the_name_and_the_bytes_must_agree() {
        assert_eq!(classify("Report.PDF", b"%PDF-1.4\n"), Ok(Format::Pdf));
        assert_eq!(classify("notes.txt", b"plain text"), Ok(Format::Text));
        assert_eq!(classify("data.csv", b"PK,name\n1,a\n"), Ok(Format::Csv), "a CSV starting with PK is text");
        assert_eq!(classify("empty.txt", b""), Ok(Format::Text));
        assert_eq!(classify("letter.docx", b"PK\x03\x04\x14\0"), Ok(Format::Docx));
        assert_eq!(classify("sheet.xls", &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]), Ok(Format::Xls));
        assert_eq!(classify("a.tar", &tar_head()), Ok(Format::Tar));
        assert_eq!(classify("a.tgz", &[0x1F, 0x8B, 8]), Ok(Format::Gzip));
        let err = classify("fake.pdf", b"just text").expect_err("text as pdf");
        assert!(err.contains("named as a PDF, but its bytes are text"), "{err}");
        let err = classify("fake.docx", b"%PDF-1.4").expect_err("pdf as docx");
        assert!(err.contains("named as a zip archive, but its bytes are a PDF"), "{err}");
        let err = classify("bin.txt", b"\0\0\0\x01").expect_err("binary as text");
        assert!(err.contains("named as text, but its bytes aren't a document format"), "{err}");
        let err = classify("photo.jpg", &[0xFF, 0xD8, 0xFF]).expect_err("photo");
        assert!(err.contains("add_media"), "{err}");
        let err = classify("app.apk", b"PK\x03\x04").expect_err("apk");
        assert!(err.contains("isn't named as a document") && err.contains(".pdf"), "{err}");
        assert!(classify(".pdf", b"%PDF-").is_err(), "a dot file has no extension");
    }

    #[test]
    fn each_format_has_a_mime_type() {
        assert_eq!(Format::Pdf.mime(), "application/pdf");
        assert_eq!(Format::Text.mime(), "text/plain");
        assert_eq!(Format::Docx.mime(), "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
        assert_eq!(Format::Epub.mime(), "application/epub+zip");
        for ext in EXTENSIONS.split(", ") {
            let f = Format::from_extension(ext.trim_start_matches('.')).unwrap_or_else(|| panic!("{ext} is listed but unknown"));
            assert!(f.mime().contains('/'), "{ext}");
        }
    }

    #[test]
    fn locations_name_a_directory_on_each_platform() {
        assert_eq!(Location::parse(None), Ok(Location::Downloads));
        assert_eq!(Location::parse(Some("documents")), Ok(Location::Documents));
        assert!(Location::parse(Some("Download")).expect_err("case").contains("`downloads` or `documents`"));
        assert_eq!(Location::Downloads.android_dir(), "/sdcard/Download");
        assert_eq!(Location::Documents.android_dir(), "/sdcard/Documents");
        assert_eq!(Location::Downloads.ios_subdir(), "Downloads");
        assert_eq!(Location::Documents.ios_subdir(), "");
    }

    #[test]
    fn ios_names_keep_the_host_name_but_never_hide() {
        assert_eq!(ios_name("Quarterly Report (final).pdf"), "Quarterly Report (final).pdf");
        assert_eq!(ios_name("..secret.txt"), "secret.txt");
        assert_eq!(ios_name("..."), "document");
    }

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(
            file_uri("/Users/me/data/Containers/Shared/AppGroup/AB-12/File Provider Storage/a b%.pdf"),
            "file:///Users/me/data/Containers/Shared/AppGroup/AB-12/File%20Provider%20Storage/a%20b%25.pdf"
        );
        assert_eq!(file_uri("/x/r\u{e9}sum\u{e9}.txt"), "file:///x/r%C3%A9sum%C3%A9.txt");
    }
}
