//! The layering of the device model and the 3D body (#2633): `body` builds on the device model,
//! never the other way, so the device model compiles and tests without the body table and its
//! meshes. Screen geometry they share lives in `screen_spec`, below both.

use std::path::{Path, PathBuf};

/// The device model: modules that must not name `body`. A directory module is its whole tree.
const DEVICE_MODEL: [&str; 13] = [
    "carplay",
    "device",
    "duo",
    "fold",
    "form_factor",
    "hid",
    "ios_display",
    "logcat",
    "overlay",
    "rotation",
    "safe_area",
    "screen_spec",
    "window",
];

fn rust_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for e in std::fs::read_dir(path).expect("read dir") {
            rust_files(&e.expect("entry").path(), out);
        }
    } else if path.extension().is_some_and(|e| e == "rs") {
        out.push(path.to_owned());
    }
}

/// Whether `line`'s code (its `//` comment dropped) names the `body` module: `body::`, or a
/// `crate::{.., body, ..}` import list.
fn names_body(line: &str) -> bool {
    let code = line.split("//").next().unwrap_or_default();
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let word_at = |needle: &str| code.match_indices(needle).any(|(i, _)| !code[..i].ends_with(ident));
    word_at("body::") || (code.contains("use crate::{") && word_at("body,")) || code.contains("crate::body")
}

#[test]
fn the_device_model_names_no_body() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut seen = 0;
    let mut offenders = Vec::new();
    for name in DEVICE_MODEL {
        let mut files = Vec::new();
        for p in [src.join(format!("{name}.rs")), src.join(name)] {
            if p.exists() {
                rust_files(&p, &mut files);
            }
        }
        assert!(!files.is_empty(), "no module `{name}` in src/");
        for f in files {
            seen += 1;
            let text = std::fs::read_to_string(&f).expect("read source");
            for (n, line) in text.lines().enumerate() {
                if names_body(line) {
                    offenders.push(format!("{}:{}: {}", f.strip_prefix(&src).expect("under src").display(), n + 1, line.trim()));
                }
            }
        }
    }
    assert!(seen >= DEVICE_MODEL.len());
    assert!(offenders.is_empty(), "the device model must not use `body` (screen geometry is in `screen_spec`):\n{}", offenders.join("\n"));
}

#[test]
fn the_scan_sees_a_body_path() {
    assert!(names_body("use crate::body::Screen;"));
    assert!(names_body("    let b = crate::body::get(id);"));
    assert!(names_body("use crate::{body, device};"));
    assert!(!names_body("// the body::Screen of a type"));
    assert!(!names_body("use crate::http_body::Chunk;"));
    assert!(!names_body("let body = reply.body;"));
}
