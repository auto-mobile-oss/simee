//! The fork's `simee/exports.txt` (auto-mobile-oss/gfxstream, kept in `exports.txt` with its
//! provenance) must list exactly the `stream_renderer_*` names `src/lib.rs` and `src/gl_channel.rs` look up: a renderer
//! release that drops one fails to load, and one that adds one nobody calls is dead weight.
use std::collections::BTreeSet;

fn exported() -> BTreeSet<String> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/exports.txt")).expect("exports.txt");
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
}

/// The names `sym!(h, "stream_renderer_...")` looks up in `src/lib.rs` and `src/gl_channel.rs`.
fn declared() -> BTreeSet<String> {
    let read = |file: &str| std::fs::read_to_string(format!("{}/src/{file}", env!("CARGO_MANIFEST_DIR"))).expect(file);
    let src = read("lib.rs") + &read("gl_channel.rs");
    src.lines()
        .filter_map(|l| l.split_once("sym!(h, \"")?.1.split_once('"'))
        .map(|(name, _)| name.to_owned())
        .filter(|n| n.starts_with("stream_renderer_"))
        .collect()
}

#[test]
fn the_forks_export_list_is_what_the_loader_looks_up() {
    let (fork, lib) = (exported(), declared());
    assert!(lib.len() >= 20, "found only {} lookups in src/lib.rs: did the sym! macro change?", lib.len());
    let missing: Vec<_> = lib.difference(&fork).collect();
    let extra: Vec<_> = fork.difference(&lib).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "exports.txt and src/lib.rs differ: the fork lacks {missing:?}, src/lib.rs never looks up {extra:?} \
         (update exports.txt from the fork's simee/exports.txt at the pinned tag, or the loader)"
    );
}

#[test]
fn every_export_is_a_c_identifier() {
    for n in exported() {
        assert!(n.starts_with("stream_renderer_") && n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{n}");
    }
}
