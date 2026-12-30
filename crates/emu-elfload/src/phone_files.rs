//! Which paths of a phone's are its fonts and the certificates it trusts, and where those files are on this host: one
//! rule for both hosts, so the file functions of the Mac's loader (`bionic/files.rs`) and of x86-64 Linux's
//! (`os/linux/bionic/files.rs`) answer the same paths with the same files. `Natives.systemFonts` says the fonts'
//! folder, and `Natives.network` the certificates', which only a run with a network has.

use std::ffi::{CStr, CString, c_char};
use std::sync::OnceLock;

static FOLDER: OnceLock<CString> = OnceLock::new();

static CERTIFICATES: OnceLock<CString> = OnceLock::new();

/// Keeps the folder of the certificates `Natives.network` named.
pub fn set_certificates(folder: CString) {
    let _ = CERTIFICATES.set(folder);
}

/// Where the phone's `path` is in the certificates' `folder`: the folder a phone keeps them in, before Android 14 and
/// from it on, or a file directly in it.
pub fn certificate(folder: &[u8], path: &[u8]) -> Option<CString> {
    let rest =
        [&b"/system/etc/security/cacerts"[..], b"/apex/com.android.conscrypt/cacerts"].iter().find_map(|at| path.strip_prefix(*at))?;
    if matches!(rest, b"" | b"/") {
        return CString::new(folder).ok();
    }
    let name = rest.strip_prefix(b"/")?;
    (name != b"." && name != b".." && !name.contains(&b'/')).then(|| CString::new([folder, b"/", name].concat()).ok()).flatten()
}

/// Keeps the folder `Natives.systemFonts` named. A second folder would be a mistake of simee's: the first one stays.
pub fn set_folder(folder: CString) {
    let _ = FOLDER.set(folder);
}

/// The folder of the fonts and their list, once the program has named it.
pub fn folder() -> Option<&'static CStr> {
    FOLDER.get().map(CString::as_c_str)
}

/// The name of the file in the fonts folder that the phone's `path` stands for: a name directly below `/system/fonts/`,
/// or `fonts.xml` for the phone's list at `/system/etc/fonts.xml`. Never a name that leaves the folder (`.`, `..`, a
/// slash) and never an empty one. Allocates nothing.
pub fn name(path: &[u8]) -> Option<&[u8]> {
    let rest = path.strip_prefix(b"/system/")?;
    let name = if rest == b"etc/fonts.xml" { &b"fonts.xml"[..] } else { rest.strip_prefix(b"fonts/")? };
    (!name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/')).then_some(name)
}

/// The file in `folder` that the phone's `path` is, when it is a font or their list.
pub fn target(folder: &[u8], path: &[u8]) -> Option<CString> {
    CString::new([folder, b"/", name(path)?].concat()).ok()
}

/// Where the file at a phone's `path` is, when it is a font, their list or a certificate and the folder is known. A
/// path that is none of them allocates nothing.
///
/// # Safety
/// `path` is null or a string that ends.
pub unsafe fn file(path: *const c_char) -> Option<CString> {
    if path.is_null() {
        return None;
    }
    // SAFETY: a string, as every function that takes a path is given.
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    FOLDER.get().and_then(|f| target(f.to_bytes(), path)).or_else(|| CERTIFICATES.get().and_then(|f| certificate(f.to_bytes(), path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_font_or_the_list_is_a_name_in_the_folder() {
        assert_eq!(name(b"/system/fonts/Roboto-Regular.ttf"), Some(&b"Roboto-Regular.ttf"[..]));
        assert_eq!(name(b"/system/fonts/NotoSansCJK-Regular.ttc"), Some(&b"NotoSansCJK-Regular.ttc"[..]));
        assert_eq!(name(b"/system/etc/fonts.xml"), Some(&b"fonts.xml"[..]));
        // Dots inside a name are a name's own.
        assert_eq!(name(b"/system/fonts/..a"), Some(&b"..a"[..]));
        assert_eq!(name(b"/system/fonts/.hidden"), Some(&b".hidden"[..]));
    }

    #[test]
    fn no_path_leaves_the_folder() {
        for path in [
            &b"/system/fonts/.."[..],
            b"/system/fonts/.",
            b"/system/fonts/../fonts.xml",
            b"/system/fonts/../../etc/passwd",
            b"/system/fonts/sub/Roboto-Regular.ttf",
            b"/system/fonts//Roboto-Regular.ttf",
            b"/system/fonts/Roboto-Regular.ttf/",
            b"/system/fonts/",
            b"/system/fonts",
            b"/system/etc/fonts.xml/",
            b"/system/etc/other.xml",
            b"/system/etc/../fonts/Roboto-Regular.ttf",
            b"/system//fonts/Roboto-Regular.ttf",
            b"/system/",
            b"/system",
            b"//system/fonts/Roboto-Regular.ttf",
            b"system/fonts/Roboto-Regular.ttf",
            b"/vendor/fonts/Roboto-Regular.ttf",
            b"/product/fonts/Roboto-Regular.ttf",
            b"fonts/Roboto-Regular.ttf",
            b"Roboto-Regular.ttf",
            b"",
        ] {
            assert_eq!(name(path), None, "{}", String::from_utf8_lossy(path));
        }
    }

    #[test]
    fn a_certificate_or_their_folder_is_in_the_hosts() {
        for at in ["/system/etc/security/cacerts", "/apex/com.android.conscrypt/cacerts"] {
            let of = |rest: &str| certificate(b"/tmp/c", format!("{at}{rest}").as_bytes()).map(|c| c.to_string_lossy().into_owned());
            assert_eq!(of(""), Some("/tmp/c".into()));
            assert_eq!(of("/"), Some("/tmp/c".into()));
            assert_eq!(of("/00673b5b.0"), Some("/tmp/c/00673b5b.0".into()));
            for no in ["/..", "/.", "/../x", "/a/b", "//a", "x", "-old/a.0"] {
                assert_eq!(of(no), None, "{at}{no}");
            }
        }
        assert_eq!(certificate(b"/tmp/c", b"/system/etc/security"), None);
    }

    #[test]
    fn the_target_is_in_the_folder() {
        assert_eq!(target(b"/tmp/f", b"/system/fonts/A.ttf").as_deref(), Some(c"/tmp/f/A.ttf"));
        assert_eq!(target(b"/tmp/f", b"/system/etc/fonts.xml").as_deref(), Some(c"/tmp/f/fonts.xml"));
        assert_eq!(target(b"/tmp/f", b"/system/fonts/../x"), None);
        // A name with a NUL has no C string: nothing is opened.
        assert_eq!(target(b"/tmp/f", b"/system/fonts/a\0b"), None);
    }
}
