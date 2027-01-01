//! `add_media` (#163): photos and videos from host files put into a device's library, so its
//! photo picker and Photos app see them. What is decided before any device is touched lives here:
//! which files are images or videos (by extension and by their first bytes, which must agree),
//! which formats each platform takes, safe file names and the album directory on an Android
//! device, and the media scan each Android API level answers to. No I/O.

use std::collections::HashSet;

use sim_core::platform::Platform;

/// How many bytes of a file [`classify`] looks at.
pub const HEAD_BYTES: usize = 16;

/// At most this many files in one call.
pub const MAX_FILES: usize = 100;

/// The album (a directory under `/sdcard/DCIM`) Android files go to when the call names none.
pub const DEFAULT_ALBUM: &str = "simee";

/// The longest file stem a device name keeps, in bytes (every byte ASCII).
const MAX_STEM: usize = 80;

/// The longest album name.
const MAX_ALBUM: usize = 64;

/// A photo or a video.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Video => "video",
        }
    }
}

/// A container or image format, as the file's bytes say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Jpeg,
    Png,
    Gif,
    Webp,
    Bmp,
    Heic,
    Avif,
    Mp4,
    Mov,
    ThreeGp,
    Matroska,
}

impl Format {
    pub fn kind(self) -> Kind {
        match self {
            Format::Jpeg | Format::Png | Format::Gif | Format::Webp | Format::Bmp | Format::Heic | Format::Avif => Kind::Image,
            Format::Mp4 | Format::Mov | Format::ThreeGp | Format::Matroska => Kind::Video,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Format::Jpeg => "jpeg",
            Format::Png => "png",
            Format::Gif => "gif",
            Format::Webp => "webp",
            Format::Bmp => "bmp",
            Format::Heic => "heic",
            Format::Avif => "avif",
            Format::Mp4 => "mp4",
            Format::Mov => "mov",
            Format::ThreeGp => "3gp",
            Format::Matroska => "webm",
        }
    }

    /// The MIME type pickers filter on.
    pub fn mime(self) -> &'static str {
        match self {
            Format::Jpeg => "image/jpeg",
            Format::Png => "image/png",
            Format::Gif => "image/gif",
            Format::Webp => "image/webp",
            Format::Bmp => "image/bmp",
            Format::Heic => "image/heic",
            Format::Avif => "image/avif",
            Format::Mp4 => "video/mp4",
            Format::Mov => "video/quicktime",
            Format::ThreeGp => "video/3gpp",
            Format::Matroska => "video/webm",
        }
    }

    /// The format a file extension names (any case), if it is one this module knows.
    pub fn from_extension(ext: &str) -> Option<Format> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => Format::Jpeg,
            "png" => Format::Png,
            "gif" => Format::Gif,
            "webp" => Format::Webp,
            "bmp" => Format::Bmp,
            "heic" | "heif" => Format::Heic,
            "avif" => Format::Avif,
            "mp4" | "m4v" => Format::Mp4,
            "mov" | "qt" => Format::Mov,
            "3gp" | "3g2" => Format::ThreeGp,
            "webm" | "mkv" => Format::Matroska,
            _ => return None,
        })
    }

    /// The format a file's first bytes say, if they are one this module knows.
    pub fn sniff(head: &[u8]) -> Option<Format> {
        let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
        if at(0, &[0xFF, 0xD8, 0xFF]) {
            return Some(Format::Jpeg);
        }
        if at(0, b"\x89PNG\r\n\x1a\n") {
            return Some(Format::Png);
        }
        if at(0, b"GIF87a") || at(0, b"GIF89a") {
            return Some(Format::Gif);
        }
        if at(0, b"RIFF") && at(8, b"WEBP") {
            return Some(Format::Webp);
        }
        if at(0, b"BM") && head.len() >= 14 {
            return Some(Format::Bmp);
        }
        if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) {
            return Some(Format::Matroska);
        }
        // ISO base media files (MP4, QuickTime, 3GP, HEIF, AVIF) start with a box; `ftyp`'s major
        // brand says which. An older QuickTime file can start with another box.
        if at(4, b"ftyp") {
            let brand = head.get(8..12)?;
            return Some(match brand {
                b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1" => Format::Heic,
                b"avif" | b"avis" => Format::Avif,
                b"qt  " => Format::Mov,
                [b'3', b'g', ..] => Format::ThreeGp,
                _ => Format::Mp4,
            });
        }
        if at(4, b"moov") || at(4, b"mdat") || at(4, b"wide") || at(4, b"pnot") {
            return Some(Format::Mov);
        }
        None
    }

    /// Why `platform` (at Android API level `api`, when known) can't take this format, if it can't.
    pub fn refusal(self, platform: Platform, api: Option<u32>) -> Option<String> {
        match platform {
            Platform::Ios => match self {
                Format::Matroska => Some("iOS Photos doesn't take WebM or Matroska video: convert it to MP4 or MOV".into()),
                _ => None,
            },
            Platform::Android => {
                let since = match self {
                    // The platform's own HEIF decoder, which pickers use, is API 28's; AVIF's is 31's.
                    Format::Heic => 28,
                    Format::Avif => 31,
                    _ => return None,
                };
                api.filter(|&a| a < since)
                    .map(|a| format!("this device is API {a}: Android decodes {} images from API {since}", self.name().to_uppercase()))
            }
        }
    }
}

/// What one host file is, checked before the device is touched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub kind: Kind,
    pub format: Format,
}

/// What the file `name` (its file name) with first bytes `head` is: its extension and its bytes
/// must both name an image, or both a video.
pub fn classify(name: &str, head: &[u8]) -> Result<Media, String> {
    let ext = extension(name);
    let named = ext.and_then(Format::from_extension).ok_or_else(|| {
        format!(
            "`{name}` isn't named as a photo or video (.jpg, .jpeg, .png, .gif, .webp, .bmp, .heic, .heif, .avif, .mp4, .m4v, \
             .mov, .3gp, .webm, .mkv)"
        )
    })?;
    let read = Format::sniff(head)
        .ok_or_else(|| format!("`{name}` is named as {}, but its bytes aren't an image or video simee knows", article(named)))?;
    if named.kind() != read.kind() {
        return Err(format!("`{name}` is named as {}, but its bytes are {}", article(named), article(read)));
    }
    Ok(Media { kind: read.kind(), format: read })
}

fn article(f: Format) -> String {
    let name = f.name().to_uppercase();
    let a = if matches!(f, Format::Avif | Format::Mp4 | Format::Mov) { "an" } else { "a" };
    format!("{a} {name} {}", f.kind().name())
}

/// The extension of the file name `name`, if it has one.
pub(crate) fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then_some(ext)
}

/// `name` as a file name the device keeps: ASCII letters, digits, `-`, `_` and `.` (anything else
/// becomes `_`, runs of it one), no leading dot, a stem of at most 80 bytes, and the extension in
/// lowercase. Never empty: a name with nothing left is `media`.
pub fn safe_name(name: &str) -> String {
    let (stem, ext) = match extension(name) {
        Some(ext) => (&name[..name.len() - ext.len() - 1], Some(ext)),
        None => (name, None),
    };
    let mut out = String::new();
    for c in stem.chars() {
        let c = if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' };
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_start_matches(['.', '_']).trim_end_matches('_');
    let mut stem: String = out.chars().take(MAX_STEM).collect();
    if stem.is_empty() {
        stem = "media".into();
    }
    match ext.map(safe_ext) {
        Some(ext) if !ext.is_empty() => format!("{stem}.{ext}"),
        _ => stem,
    }
}

fn safe_ext(ext: &str) -> String {
    ext.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// `name`, or the first of `name-2`, `name-3`, ... (before its extension) not in `taken`, which
/// then holds it: files already in the album, and the ones this call added, are never replaced.
/// `/sdcard` ignores case (sdcardfs, then FUSE), so names are compared, and `taken` holds them,
/// in ASCII lowercase: `a.jpg` beside an `A.jpg` would replace it.
pub fn unique_name(name: &str, taken: &mut HashSet<String>) -> String {
    let (stem, ext) = match extension(name) {
        Some(ext) => (&name[..name.len() - ext.len() - 1], format!(".{ext}")),
        None => (name, String::new()),
    };
    let mut candidate = name.to_owned();
    let mut n = 2u32;
    while taken.contains(&candidate.to_ascii_lowercase()) {
        candidate = format!("{stem}-{n}{ext}");
        n += 1;
    }
    taken.insert(candidate.to_ascii_lowercase());
    candidate
}

/// The album directory under `/sdcard/DCIM` for `album` (the default when `None`): one path part
/// of ASCII letters, digits, `-`, `_` and `.`, at most 64 bytes, not starting with a dot.
pub fn album(album: Option<&str>) -> Result<String, String> {
    let name = album.unwrap_or(DEFAULT_ALBUM);
    let ok = !name.is_empty()
        && name.len() <= MAX_ALBUM
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "album `{name}` isn't a directory name simee writes: 1 to {MAX_ALBUM} ASCII letters, digits, `-`, `_` or `.`, not starting with `.`"
        ))
    }
}

/// The album's directory on an Android device.
pub fn album_dir(album: &str) -> String {
    format!("/sdcard/DCIM/{album}")
}

/// Android's commands, as argument vectors for the device's shell.
pub mod android {
    /// One command's words.
    pub type Argv = Vec<String>;

    fn argv(words: &[&str]) -> Argv {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    /// The first API level whose MediaProvider scans one file on `content call`'s `scan_file`.
    pub const SCAN_FILE_CALL: u32 = 30;

    /// The media provider's package before the mainline module (API 26 to 29), which a scan
    /// broadcast names: an implicit broadcast reaches no manifest receiver from API 26.
    const LEGACY_PROVIDER: &str = "com.android.providers.media";

    /// Where `/sdcard` is, as the media store records a file's `_data`.
    pub const STORAGE_ROOT: &str = "/storage/emulated/0";

    /// What lists the album's files (an error or nothing when it doesn't exist yet).
    pub fn list(dir: &str) -> Argv {
        argv(&["ls", "-1", dir])
    }

    /// [`list`], each folder's name ended by `/`.
    pub fn list_marked(dir: &str) -> Argv {
        argv(&["ls", "-1p", dir])
    }

    /// The scan for the file at `path`: the media provider's `scan_file` call from API 30, the
    /// scanner broadcast below it. From API 30 there is no broadcast to fall back on: the
    /// provider is the mainline module, whose package varies by image, so an unaddressed broadcast
    /// reaches no receiver; it indexes a file written to shared storage when it is closed instead.
    pub fn scan(api: u32, path: &str) -> Argv {
        if api >= SCAN_FILE_CALL {
            return argv(&["content", "call", "--uri", "content://media", "--method", "scan_file", "--arg", path]);
        }
        let uri = format!("file://{path}");
        let mut broadcast = argv(&["am", "broadcast", "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE", "-d", &uri]);
        if api >= 26 {
            broadcast.extend(argv(&["-p", LEGACY_PROVIDER]));
        }
        broadcast
    }

    /// What asks the media store for the row of the file `name` in `album`, by its whole stored
    /// path (`/sdcard` is [`STORAGE_ROOT`] there): never `LIKE`, whose `_` and `%` are wildcards
    /// and would match another file. Both names are [`super::safe_name`]'s and [`super::album`]'s,
    /// so neither holds a quote.
    pub fn query(album: &str, name: &str) -> Argv {
        query_path(&format!("/sdcard/DCIM/{album}/{name}"))
    }

    /// What asks the media store for the row of the file at `device_path` (under `/sdcard`), by
    /// its whole stored path, as [`query`] does. The path's parts are safe names (no quote).
    pub fn query_path(device_path: &str) -> Argv {
        argv(&["content", "query", "--uri", FILES_URI, "--projection", "_id", "--where", &data_clause(device_path)])
    }

    /// The media store's table of every file, which [`query_path`] reads.
    pub const FILES_URI: &str = "content://media/external/file";

    /// The `where` clause that picks the row of the file at `device_path` by its stored path.
    pub fn data_clause(device_path: &str) -> String {
        let stored = device_path.strip_prefix("/sdcard/").map_or_else(|| device_path.to_owned(), |rest| format!("{STORAGE_ROOT}/{rest}"));
        format!("_data = '{stored}'")
    }

    /// The media store's content URI for the row `id`.
    pub fn uri(id: u64) -> String {
        format!("content://media/external/file/{id}")
    }
}

/// The file names in `ls -1`'s output (none when the directory doesn't exist yet), in ASCII
/// lowercase as [`unique_name`] compares them.
pub fn parse_list(out: &str) -> HashSet<String> {
    if out.contains("No such file or directory") {
        return HashSet::new();
    }
    out.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_ascii_lowercase).collect()
}

/// The first row's `_id` in `content query`'s output (`Row: 0 _id=42`), if it found one.
pub fn parse_row_id(out: &str) -> Option<u64> {
    out.lines().filter(|l| l.trim_start().starts_with("Row:")).find_map(|l| {
        let rest = &l[l.find("_id=")? + 4..];
        rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    })
}

/// Whether a scan command's output says it was taken: `content call` prints `Result: ...`, a
/// broadcast (below API 30, addressed to the provider) `Broadcast completed`; an exception, an
/// error or `Unknown` is a refusal. The broadcast's `Broadcasting: Intent { ... }` echo carries the
/// file's path, so it is skipped before matching: a file `error.jpg` or an album `Errors` is no
/// refusal.
pub fn scan_taken(out: &str) -> bool {
    let refused = out.lines().filter(|l| !l.trim_start().starts_with("Broadcasting:")).any(|l| {
        let lower = l.to_ascii_lowercase();
        ["exception", "error", "unknown", "not found", "denial", "permission"].iter().any(|w| lower.contains(w))
    });
    !refused && (out.contains("Result:") || out.contains("Broadcast completed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1];
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    fn ftyp(brand: &[u8; 4]) -> Vec<u8> {
        let mut v = vec![0, 0, 0, 0x18];
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(brand);
        v.extend_from_slice(&[0, 0, 2, 0]);
        v
    }

    #[test]
    fn bytes_name_the_format() {
        let cases: &[(Vec<u8>, Format)] = &[
            (JPEG.to_vec(), Format::Jpeg),
            (PNG.to_vec(), Format::Png),
            (b"GIF89a\x01\0\x01\0\0\0\0\0\0\0".to_vec(), Format::Gif),
            (b"RIFF\x24\0\0\0WEBPVP8 ".to_vec(), Format::Webp),
            (b"BM\x46\0\0\0\0\0\0\0\x36\0\0\0".to_vec(), Format::Bmp),
            (vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81], Format::Matroska),
            (ftyp(b"heic"), Format::Heic),
            (ftyp(b"mif1"), Format::Heic),
            (ftyp(b"avif"), Format::Avif),
            (ftyp(b"qt  "), Format::Mov),
            (ftyp(b"3gp5"), Format::ThreeGp),
            (ftyp(b"isom"), Format::Mp4),
            (ftyp(b"mp42"), Format::Mp4),
            (b"\0\0\0\x08wide\0\0\0\0mdat".to_vec(), Format::Mov),
        ];
        for (head, want) in cases {
            assert_eq!(Format::sniff(head), Some(*want), "{want:?}");
        }
        for head in [&b""[..], b"hello world, text", b"\0\0\0\0ftyp", b"BM"] {
            assert_eq!(Format::sniff(head), None, "{head:?}");
        }
    }

    #[test]
    fn the_name_and_the_bytes_must_agree_on_photo_or_video() {
        assert_eq!(classify("IMG_0001.JPG", JPEG), Ok(Media { kind: Kind::Image, format: Format::Jpeg }));
        // A PNG named .jpg is still a photo: decoders read the bytes.
        assert_eq!(classify("shot.jpg", PNG).expect("png").format, Format::Png);
        assert_eq!(classify("clip.MOV", &ftyp(b"qt  ")).expect("mov").kind, Kind::Video);
        assert_eq!(classify("clip.mp4", &ftyp(b"isom")).expect("mp4").kind, Kind::Video);
        let err = classify("clip.mp4", JPEG).expect_err("jpeg as mp4");
        assert!(err.contains("named as an MP4 video, but its bytes are a JPEG image"), "{err}");
        let err = classify("notes.txt", b"hello").expect_err("txt");
        assert!(err.contains("isn't named as a photo or video"), "{err}");
        let err = classify("photo.png", b"hello there, world").expect_err("text");
        assert!(err.contains("bytes aren't an image or video"), "{err}");
        assert!(classify(".jpg", JPEG).is_err(), "a dot file has no extension");
        assert!(classify("jpg", JPEG).is_err());
    }

    #[test]
    fn each_platform_refuses_what_it_cannot_show() {
        assert!(Format::Matroska.refusal(Platform::Ios, None).expect("webm").contains("MP4 or MOV"));
        assert_eq!(Format::Heic.refusal(Platform::Ios, None), None);
        assert_eq!(Format::Matroska.refusal(Platform::Android, Some(24)), None);
        assert!(Format::Heic.refusal(Platform::Android, Some(27)).expect("27").contains("API 27: Android decodes HEIC images from API 28"));
        assert_eq!(Format::Heic.refusal(Platform::Android, Some(28)), None);
        assert!(Format::Avif.refusal(Platform::Android, Some(30)).is_some());
        assert_eq!(Format::Avif.refusal(Platform::Android, Some(31)), None);
        assert_eq!(Format::Avif.refusal(Platform::Android, None), None);
    }

    #[test]
    fn names_are_safe_for_the_device() {
        assert_eq!(safe_name("IMG_0001.JPG"), "IMG_0001.jpg");
        assert_eq!(safe_name("my holiday (1).jpeg"), "my_holiday_1.jpeg");
        assert_eq!(safe_name("..hidden.png"), "hidden.png");
        assert_eq!(safe_name("'; rm -rf $HOME.mp4"), "rm_-rf_HOME.mp4");
        assert_eq!(safe_name("日本.png"), "media.png");
        assert_eq!(safe_name("noext"), "noext");
        let long = format!("{}.mov", "a".repeat(200));
        assert_eq!(safe_name(&long), format!("{}.mov", "a".repeat(MAX_STEM)));
        for name in ["a'b.jpg", "a\"b.jpg", "a b.jpg", "a%b.jpg", "a/b.jpg"] {
            assert!(safe_name(name).chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)), "{name}");
        }
    }

    #[test]
    fn a_name_already_taken_gets_a_number() {
        let mut taken: HashSet<String> = ["a.jpg".to_owned(), "a-2.jpg".to_owned()].into();
        assert_eq!(unique_name("a.jpg", &mut taken), "a-3.jpg");
        assert_eq!(unique_name("a.jpg", &mut taken), "a-4.jpg");
        assert_eq!(unique_name("b.mp4", &mut taken), "b.mp4");
        assert_eq!(unique_name("b.mp4", &mut taken), "b-2.mp4");
        assert_eq!(unique_name("noext", &mut taken), "noext");
        assert_eq!(unique_name("noext", &mut taken), "noext-2");
    }

    #[test]
    fn names_differing_only_in_case_are_the_same_file() {
        let mut taken = parse_list("A.jpg\nClip.MP4\n");
        assert_eq!(unique_name("a.jpg", &mut taken), "a-2.jpg");
        assert_eq!(unique_name("clip.mp4", &mut taken), "clip-2.mp4");
        assert_eq!(unique_name("A-2.JPG", &mut taken), "A-2-2.JPG");
    }

    #[test]
    fn albums_are_one_plain_directory() {
        assert_eq!(album(None).as_deref(), Ok("simee"));
        assert_eq!(album(Some("Camera")).as_deref(), Ok("Camera"));
        assert_eq!(album_dir("Camera"), "/sdcard/DCIM/Camera");
        for bad in ["", "..", ".hidden", "a/b", "a b", "it's", &"x".repeat(65)] {
            assert!(album(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_scan_follows_the_api_level() {
        let path = "/sdcard/DCIM/simee/a.jpg";
        // From API 30 only the call: an unaddressed broadcast would reach no receiver.
        assert_eq!(
            android::scan(34, path).join(" "),
            "content call --uri content://media --method scan_file --arg /sdcard/DCIM/simee/a.jpg"
        );
        assert_eq!(android::scan(30, path)[0], "content");
        let s = android::scan(29, path).join(" ");
        assert!(s.starts_with("am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d file:///sdcard/DCIM/simee/a.jpg"), "{s}");
        assert!(s.ends_with("-p com.android.providers.media"), "{s}");
        let s = android::scan(24, path);
        assert!(!s.contains(&"-p".to_owned()), "{s:?}");
    }

    #[test]
    fn outputs_are_read() {
        assert!(scan_taken("Result: Bundle[{_data=content://media/external_primary/file/31}]\n"));
        assert!(scan_taken("Broadcasting: Intent { act=android.intent.action.MEDIA_SCANNER_SCAN_FILE }\nBroadcast completed: result=0\n"));
        assert!(!scan_taken("Error while accessing provider:media\njava.lang.SecurityException: ...\n"));
        assert!(!scan_taken("Unknown method scan_file"));
        assert!(!scan_taken(""));
    }

    #[test]
    fn a_path_in_the_broadcast_echo_is_no_refusal() {
        let echo = "Broadcasting: Intent { act=android.intent.action.MEDIA_SCANNER_SCAN_FILE dat=file:///sdcard/DCIM/Errors/error.jpg flg=0x400000 pkg=com.android.providers.media }\n";
        assert!(scan_taken(&format!("{echo}Broadcast completed: result=0\n")));
        let unknown = "Broadcasting: Intent { act=android.intent.action.MEDIA_SCANNER_SCAN_FILE dat=file:///sdcard/DCIM/Camera/unknown-permission.png }\n";
        assert!(scan_taken(&format!("{unknown}Broadcast completed: result=0\n")));
        // A real refusal after the echo still reads as refused.
        assert!(!scan_taken(&format!(
            "{echo}Security exception: Permission Denial: not allowed to send broadcast\nBroadcast completed: result=0\n"
        )));
        assert!(!scan_taken(&format!("{echo}Error: Activity not started, unknown action\n")));
        assert_eq!(parse_row_id("Row: 0 _id=1234\n"), Some(1234));
        assert_eq!(parse_row_id("No result found.\n"), None);
        assert_eq!(android::uri(7), "content://media/external/file/7");
        assert_eq!(android::query("simee", "a.jpg").last().map(String::as_str), Some("_data = '/storage/emulated/0/DCIM/simee/a.jpg'"));
        // No wildcard: `_` in a safe name is itself.
        let clause = android::query("my_album", "a_b.jpg").pop().expect("clause");
        assert_eq!(clause, "_data = '/storage/emulated/0/DCIM/my_album/a_b.jpg'");
        assert!(!clause.contains("LIKE") && !clause.contains('%'), "{clause}");
        assert_eq!(
            android::query_path("/sdcard/Download/report.pdf").last().map(String::as_str),
            Some("_data = '/storage/emulated/0/Download/report.pdf'")
        );
        assert_eq!(parse_list("ls: /sdcard/DCIM/simee: No such file or directory\n"), HashSet::new());
        assert_eq!(parse_list("a.jpg\nB.MP4\n"), ["a.jpg".to_owned(), "b.mp4".to_owned()].into());
    }
}
