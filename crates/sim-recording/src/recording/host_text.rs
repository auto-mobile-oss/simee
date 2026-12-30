//! Text another program wrote (ffmpeg's last line, an I/O error) as a manifest may hold it: no
//! host path, home folder or user name, since a recording's directory is copied to other places.
//! [`mask`] errs on the side of taking too much out. It isn't `sim_core::redact::mask_home`,
//! which keeps the rest of a path and ends a home folder's name at its first blank.

use std::borrow::Cow;
use std::path::Path;
use std::sync::OnceLock;

/// What stands for the folders of a host path: `/opt/tools/bin/ffmpeg` is `<path>/ffmpeg`.
pub const PATH_MARK: &str = "<path>";

/// Words a folder's name may have after its first (`Application Support`) for the path to go on.
const MAX_SPACES: usize = 3;

/// Folders that hold home folders, on any host (`/Users/x`, `/var/home/x`, `\\nas\home\x`).
const HOMES: [&str; 2] = ["users", "home"];

/// Schemes whose addresses stay; any other (`file`, `ssh`, `smb`) names a file on a host.
const WEB: [&str; 4] = ["http:", "https:", "ws:", "wss:"];

/// The user this runs as: what to look for beside the shapes every host's paths have.
#[derive(Clone, Debug, Default)]
pub struct Owner {
    home: Option<String>,
    names: Vec<String>,
}

impl Owner {
    /// The user `name` with the home folder `home` (ignored when empty or the root).
    pub fn new(home: Option<&str>, name: Option<&str>) -> Owner {
        let home = home.map(|h| h.trim_end_matches(is_sep)).filter(|h| h.contains(is_sep) && h.len() > 1);
        let folder = home.and_then(|h| h.rsplit(is_sep).next());
        let names = name.into_iter().chain(folder).filter(|n| !n.is_empty()).map(str::to_owned).collect();
        Owner { home: home.map(str::to_owned), names }
    }

    /// This process's user, read once.
    pub fn host() -> &'static Owner {
        static HOST: OnceLock<Owner> = OnceLock::new();
        HOST.get_or_init(|| {
            let var = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()));
            Owner::new(var(&["HOME", "USERPROFILE"]).as_deref(), var(&["USER", "USERNAME", "LOGNAME"]).as_deref())
        })
    }

    /// Whether `text` holds one of the user's names as a whole word.
    fn is_named_in(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        self.names.iter().map(|n| n.to_lowercase()).any(|name| {
            text.match_indices(&name).any(|(i, found)| {
                let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                !word(text[..i].chars().next_back()) && !word(text[i + found.len()..].chars().next())
            })
        })
    }
}

/// `text` with paths under the recording's directory `dir` made relative to it, and every other
/// absolute path cut to [`PATH_MARK`] and its last name. That name goes too when it is a home
/// folder or holds the user's name. Web addresses stay, less a user in them. Masking masked text
/// changes nothing.
pub fn mask(text: &str, dir: Option<&Path>, owner: &Owner) -> String {
    let dir = dir.map(|d| d.display().to_string()).filter(|d| d.len() > 1);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let (before, rest) = text.split_at(at);
        if let Some(n) = dir.as_deref().and_then(|d| starts_with_folder(rest, d)) {
            let inside = rest[n..].starts_with(is_sep);
            out.push_str(if inside { "" } else { "." });
            at += n + usize::from(inside);
        } else if rest.starts_with("//") && WEB.iter().any(|w| ends_with_word(before, w)) {
            let n = rest.find(ends_word).unwrap_or(rest.len());
            out.push_str(&mask_web(&rest[..n], owner));
            at += n;
        } else if let Some(n) = path_at(before, rest, owner) {
            out.push_str(&masked_path(&rest[..n], owner));
            at += n;
        } else {
            out.push(c);
            at += c.len_utf8();
        }
    }
    out
}

fn is_sep(c: char) -> bool {
    matches!(c, '/' | '\\')
}

/// What ends a path or an address wherever it stands.
fn is_hard_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '"' | '`' | '<' | '>' | '|')
}

fn ends_word(c: char) -> bool {
    c.is_whitespace() || is_hard_end(c) || c == '\''
}

fn ends_with_word(before: &str, word: &str) -> bool {
    before.strip_suffix(word).is_some_and(|b| !b.ends_with(char::is_alphanumeric))
}

/// The length of `folder` at the start of `text`, written with either separator (and in either
/// case on a drive), when its last name ends there.
fn starts_with_folder(text: &str, folder: &str) -> Option<usize> {
    let drive = folder.as_bytes().get(1) == Some(&b':');
    let same = |a: char, b: char| a == b || (is_sep(a) && is_sep(b)) || (drive && a.to_lowercase().eq(b.to_lowercase()));
    let mut chars = text.char_indices();
    for want in folder.chars() {
        chars.next().filter(|(_, c)| same(*c, want))?;
    }
    let end = chars.next().map_or(text.len(), |(i, _)| i);
    let goes_on = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    (!text[end..].starts_with(goes_on)).then_some(end)
}

/// `text` with its `%2F`s read; bytes that are no text are replaced.
fn decoded(text: &str) -> Cow<'_, str> {
    if !text.contains('%') {
        return Cow::Borrowed(text);
    }
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |i: usize| b.get(i).and_then(|b| char::from(*b).to_digit(16)).and_then(|d| u8::try_from(d).ok());
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push(high * 16 + low);
                i += 3;
            }
            (byte, ..) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    Cow::Owned(String::from_utf8_lossy(&out).into_owned())
}

/// Whether `text` begins with a percent-encoded separator (`%2F`, `%5C`).
fn encoded_sep(text: &str) -> bool {
    text.get(..3).is_some_and(|t| t.eq_ignore_ascii_case("%2f") || t.eq_ignore_ascii_case("%5c"))
}

/// Whether a path can begin after `before`: not in the middle of a word, a relative path or a
/// number (`24/1`), nor right after [`PATH_MARK`]. A one-letter option (`-I/opt/x`) is no word.
fn boundary(before: &str) -> bool {
    let mut last = before.chars().rev();
    match last.next() {
        None => true,
        Some(c) if c.is_ascii_alphabetic() && last.next() == Some('-') => last.next().is_none_or(char::is_whitespace),
        Some(c) => !(c.is_alphanumeric() || is_sep(c) || matches!(c, '.' | '_' | '-' | '+' | '~' | '>' | ')' | '%')),
    }
}

/// Whether `path` begins with a separator and a folder of homes with something in it.
fn enters_homes(path: &str) -> bool {
    let mut parts = path.strip_prefix(is_sep).unwrap_or("").splitn(2, is_sep);
    let folder = parts.next().unwrap_or("");
    HOMES.iter().any(|h| folder.eq_ignore_ascii_case(h)) && parts.next().is_some_and(|r| r.chars().next().is_some_and(|c| !ends_word(c)))
}

/// The length of the absolute path `rest` begins with, if it does: `/x`, `//x`, `~/x`, `C:\x`,
/// `C:/x`, `\\host\x`, one percent-encoded, or a home folder even in the middle of a word.
fn path_at(before: &str, rest: &str, owner: &Owner) -> Option<usize> {
    if let Some(home) = owner.home.as_deref().and_then(|h| starts_with_folder(rest, h)) {
        return Some(if rest[home..].starts_with(is_sep) { path_len(rest, home) } else { home });
    }
    let b = rest.as_bytes();
    let sep = |i: usize| b.get(i).is_some_and(|b| is_sep(char::from(*b)));
    let named = |i: usize| b.get(i).is_some_and(|b| !b.is_ascii_whitespace());
    let drive = b[0].is_ascii_alphabetic() && b.get(1) == Some(&b':') && sep(2);
    let starts = (b[0] == b'/' && named(1)) || (b[0] == b'~' && sep(1)) || (rest.starts_with("\\\\") && named(2)) || drive;
    if (starts && boundary(before)) || enters_homes(rest) {
        return Some(path_len(rest, if drive { 2 } else { 0 }));
    }
    let encoded = &rest[..rest.find(|c| ends_word(c) || matches!(c, '&' | '#')).unwrap_or(rest.len())];
    let drive = b[0].is_ascii_alphabetic() && rest.get(1..4).is_some_and(|t| t.eq_ignore_ascii_case("%3a")) && encoded_sep(&rest[4..]);
    let after_colon = before.len().checked_sub(3).and_then(|i| before.get(i..)).is_some_and(|t| t.eq_ignore_ascii_case("%3a"));
    let starts = (encoded_sep(rest) && encoded.len() > 3) || drive;
    (starts && (boundary(before) || after_colon || enters_homes(&decoded(encoded)))).then_some(encoded.len())
}

/// How long the path at the start of `rest` is, looking from `from`. A blank or a mark ends it
/// unless a folder's name clearly goes on past it (`Application Support/x`, `Program Files (x86)\x`);
/// the name of a home folder goes on to the next separator.
fn path_len(rest: &str, from: usize) -> usize {
    let mut part = from;
    let mut at = from;
    while let Some(c) = rest[at..].chars().next() {
        let after = &rest[at + c.len_utf8()..];
        let ends = match c {
            c if is_sep(c) => {
                let homes = HOMES.iter().any(|h| rest[part..at].eq_ignore_ascii_case(h));
                part = at + 1;
                if homes {
                    let name = home_name_len(after);
                    if !after[name..].starts_with(is_sep) || after[..name].ends_with(char::is_whitespace) {
                        return part + after[..name].trim_end().len();
                    }
                    at = part + name;
                    continue;
                }
                false
            }
            c if is_hard_end(c) => true,
            ':' | ',' | ';' if after.is_empty() || after.starts_with(char::is_whitespace) => true,
            // `(x86)\ffmpeg`: the folder's name ends here, the path doesn't.
            ')' | ']' | '}' | '\'' if after.starts_with(is_sep) => false,
            ':' | ',' | ';' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' => !goes_on(after),
            c if c.is_whitespace() => !goes_on(after),
            _ => false,
        };
        if ends {
            return at;
        }
        at += c.len_utf8();
    }
    rest.len()
}

/// How far the name of a home folder at the start of `rest` may go: to the next separator, or to
/// a mark no name goes past.
fn home_name_len(rest: &str) -> usize {
    rest.char_indices()
        .find(|(i, c)| {
            let next = rest[i + c.len_utf8()..].chars().next();
            match c {
                c if is_sep(*c) || is_hard_end(*c) => true,
                ':' | ',' | ';' => next.is_none_or(char::is_whitespace),
                '\'' | ')' | ']' | '}' => next.is_none_or(|n| !n.is_alphanumeric() && !is_sep(n)),
                _ => false,
            }
        })
        .map_or(rest.len(), |(i, _)| i)
}

/// Whether a separator follows that belongs to the same path, not to the next one.
fn goes_on(after: &str) -> bool {
    let mut spaces = 0;
    for (i, c) in after.char_indices() {
        match c {
            c if is_sep(c) => return i > 0 && !boundary(&after[..i]),
            c if is_hard_end(c) => return false,
            ':' | ',' | ';' if after[i + 1..].starts_with(char::is_whitespace) => return false,
            c if c.is_whitespace() => {
                spaces += 1;
                if spaces > MAX_SPACES {
                    return false;
                }
            }
            _ => {}
        }
    }
    false
}

/// A whole path as [`mask`] writes it.
fn masked_path(path: &str, owner: &Owner) -> String {
    let path = decoded(path);
    let mut parts = path.trim_end_matches(is_sep).rsplit(is_sep);
    let name = parts.next().unwrap_or("");
    let is_home = parts.next().is_some_and(|folder| HOMES.iter().any(|h| folder.eq_ignore_ascii_case(h)));
    let odd = name.starts_with('~') || name.contains('%') || name.chars().any(|c| c.is_control() || is_hard_end(c));
    if name.is_empty() || is_home || odd || owner.is_named_in(name) { PATH_MARK.to_owned() } else { format!("{PATH_MARK}/{name}") }
}

/// A web address from its `//`, less a user before the host, a part of it that is the user's name
/// and any path of a host in it.
fn mask_web(url: &str, owner: &Owner) -> String {
    let host_end = url[2..].find(|c| is_sep(c) || matches!(c, '?' | '#')).map_or(url.len(), |i| i + 2);
    let host = url[2..host_end].rsplit('@').next().unwrap_or("");
    let mut out = format!("//{host}");
    let mut at = host_end;
    while let Some(c) = url[at..].chars().next() {
        let (before, rest) = url.split_at(at);
        let own = owner.home.as_deref().and_then(|h| starts_with_folder(rest, h));
        let encoded = (rest.starts_with('%') || own.is_some()).then(|| path_at(before, rest, owner)).flatten();
        if let Some(n) = encoded {
            out.push_str(&masked_path(&rest[..n], owner));
            at += n;
            continue;
        }
        out.push(c);
        at += c.len_utf8();
        if is_sep(c) {
            let part = &url[at..];
            let n = part.find(|c| is_sep(c) || matches!(c, '?' | '#' | '&')).unwrap_or(part.len());
            if owner.names.iter().any(|name| decoded(&part[..n]).eq_ignore_ascii_case(name)) {
                out.push('~');
                at += n;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "/Users/sam/Library/Application Support/simee/recordings/pixel/rec-1";

    fn masked_for(text: &str, dir: &str, owner: &Owner) -> String {
        let out = mask(text, Some(Path::new(dir)), owner);
        assert_eq!(mask(&out, Some(Path::new(dir)), owner), out, "masking {text:?} again changes it");
        out
    }

    fn masked(text: &str) -> String {
        masked_for(text, DIR, &Owner::new(Some("/Users/sam"), Some("sam")))
    }

    #[test]
    fn a_file_of_the_recording_is_named_from_its_directory() {
        assert_eq!(
            masked(&format!("ffmpeg_exit_1: {DIR}/video.tmp/run-0.mp4: Invalid data found")),
            "ffmpeg_exit_1: video.tmp/run-0.mp4: Invalid data found"
        );
        assert_eq!(masked(&format!("fsync {DIR}: Input/output error (os error 5)")), "fsync .: Input/output error (os error 5)");
        assert_eq!(masked(&format!("open {DIR}2/x.mp4")), "open <path>/x.mp4", "another recording");
        let owner = Owner::new(Some(r"C:\Users\sam"), None);
        let dir = r"C:\Users\sam\simee\rec-1";
        assert_eq!(masked_for("C:/Users/sam/simee/rec-1/video.webm: bad", dir, &owner), "video.webm: bad", "either separator");
    }

    #[test]
    fn a_host_path_keeps_its_last_name_only() {
        for (text, want) in [
            ("ffmpeg 6.0 at /opt/tools/bin/ffmpeg lacks the libopus encoder", "ffmpeg 6.0 at <path>/ffmpeg lacks the libopus encoder"),
            ("Library not loaded: /usr/local/opt/x265/lib/libx265.dylib", "Library not loaded: <path>/libx265.dylib"),
            ("'/Volumes/My Disk/a b/ff mpeg/x.so': nope", "'<path>/x.so': nope"),
            ("open /tmp/a and /srv/b, then x", "open <path>/a and <path>/b, then x"),
            ("-i=/srv/media/in.mp4:/srv/b", "-i=<path>/in.mp4:<path>/b"),
            ("cc -I/opt/x/include -L/srv/lib", "cc -I<path>/include -L<path>/lib"),
            (r"C:\Program Files (x86)\ffmpeg\bin\ffmpeg.exe: not found", "<path>/ffmpeg.exe: not found"),
            (r"D:/tools/ffmpeg.exe \\nas\share\in.mp4", "<path>/ffmpeg.exe <path>/in.mp4"),
            ("file:///srv/media/in.mp4", "file:<path>/in.mp4"),
            ("ssh://host/srv/in.mp4", "ssh:<path>/in.mp4"),
            ("url=%2Fsrv%2Fmedia%2Fin.mp4&x=1", "url=<path>/in.mp4&x=1"),
            ("https://sam:pw@x.org/sam/a?from=%2FUsers%2Fother", "https://x.org/~/a?from=<path>"),
            ("/Users/other/a.log and /srv/b", "<path>/a.log and <path>/b"),
        ] {
            assert_eq!(masked(text), want);
        }
    }

    #[test]
    fn no_home_folder_or_user_name_is_left() {
        for text in [
            "/Users/sam: Permission denied",
            "at /Users/sam",
            "at /Users/other",
            "/Users/sam/Movies/My Clips/x.mp4: Permission denied",
            "/home/other/bin/ffmpeg: not found",
            "/var/home/other/x: gone",
            "/export/home/other",
            r"C:\Users\other\ffmpeg.exe: not found",
            r"\\nas\home\other\x.mp4 and \\nas\Users\other",
            "/var/folders/sam/T/x: gone",
            "/tmp/sam.log: gone",
            "/tmp/x-sam: gone",
            "cut short: /Users/sa",
            "cc -I/Users/other/include -Wl,-rpath/home/other/lib",
            "ssh://host/home/other and sftp://sam@host/home/other/x",
            "file:///Users/other%20sam/x.mp4",
            "%2FUsers%2Fother%2Fx.mp4, C%3A%5CUsers%5Cother, file%3A%2F%2F%2Fhome%2Fother",
            "/srv/a%2Fsam%2Fx",
            "/Users/other sam/x.mp4: bad",
            "/Users/other sam",
            "('/Users/other sam'): bad",
            "C:/Users/Other Sam/x.mp4: bad",
        ] {
            let out = masked(text).to_lowercase();
            for gone in ["sam", "other", "users", "home", "/sa", "movies", "clips", "var", "~/"] {
                assert!(!out.contains(gone), "{gone:?} in {out:?} of {text:?}");
            }
        }
    }

    /// The user's own folder is known, blanks and all, whichever separator a program writes.
    #[test]
    fn a_home_folder_with_a_blank_is_masked_whole() {
        let mac = Owner::new(Some("/Users/jane doe"), Some("jane"));
        let windows = Owner::new(Some(r"C:\Users\Jane Doe"), Some("Jane"));
        let odd = Owner::new(Some("/data/people/jane doe"), None);
        for (owner, text, want) in [
            (&mac, "/Users/jane doe/x.mp4: bad", "<path>/x.mp4: bad"),
            (&mac, "/Users/jane doe is full", "<path> is full"),
            (&windows, "C:/Users/Jane Doe/x.mp4: bad", "<path>/x.mp4: bad"),
            (&windows, r"c:\users\jane doe\My Clips\x.mp4: bad", "<path>/x.mp4: bad"),
            (&windows, "C:/Users/Jane Doe is full", "<path> is full"),
            (&odd, "/data/people/jane doe is full", "<path> is full"),
            // Another's: its name may go on to the next separator.
            (&odd, "/Users/ann lee roy bob may/x.mp4: bad", "<path>/x.mp4: bad"),
            (&odd, "/home/ann lee: bad", "<path>: bad"),
        ] {
            assert_eq!(masked_for(text, DIR, owner), want);
        }
    }

    #[test]
    fn text_without_a_host_path_is_left_alone() {
        for text in [
            "",
            "Error while filtering: Input/output error",
            "fps 24/1, timebase 1/1000, N/A",
            "audio_kept:audio/index.jsonl: Is a directory (os error 21)",
            "video/seg-000001.m4s: No such file or directory (os error 2)",
            "see https://ffmpeg.org/download.html or http://x.org/home/feed?q=a%2Fb",
            "no ffmpeg; install ffmpeg with `apt install ffmpeg` (or your distribution's package), or point SIMEE_FFMPEG at one",
            "a / b, 50 % / 2, 100%",
            "naïve/é: ü%",
        ] {
            assert_eq!(masked(text), text);
        }
    }
}
