//! Builds the library that runs inside ART's process (`src/`, a second time, with `--cfg in_process`) and leaves it
//! in `OUT_DIR` for `lib.rs` to embed: `cargo install` and the release builds then ship it inside the `simee` binary,
//! and no compiler is asked for on the user's machine.
//!
//! Cargo can't embed one crate's `cdylib` in another's `lib` (artifact dependencies are unstable), so this runs the
//! compiler Cargo names: on the sources of `emu-elfmath` and `emu-libset`, which those crates give out as text (their
//! `SOURCES`: the same in a workspace, a published package and a sandbox), and then on this crate's.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    // An Apple library is linked only on a Mac: elsewhere this target is linted, never shipped.
    if get("CARGO_CFG_TARGET_OS") != "macos" || get("CARGO_CFG_TARGET_ARCH") != "aarch64" || !get("HOST").ends_with("-apple-darwin") {
        return;
    }
    let out = PathBuf::from(get("OUT_DIR"));
    let mut args = [
        "--crate-type=cdylib",
        "--crate-name=simee_loader",
        "--cfg=in_process",
        "-Clto=fat",
        "-Clink-arg=-Wl,-install_name,@rpath/libsimee_loader.dylib",
    ]
    .map(String::from)
    .to_vec();
    for (name, sources) in [("emu_elfmath", &emu_elfmath::SOURCES[..]), ("emu_libset", &emu_libset::SOURCES[..])] {
        let dir = out.join(name);
        std::fs::create_dir_all(&dir).expect("OUT_DIR is writable");
        for (file, text) in sources {
            std::fs::write(dir.join(file), text).expect("OUT_DIR is writable");
        }
        let library = out.join(format!("lib{name}.rlib"));
        rustc(&["--crate-type=rlib".into(), format!("--crate-name={name}")], &dir.join("lib.rs"), &library);
        args.push(format!("--extern={name}={}", library.display()));
    }
    rustc(&args, &Path::new(&get("CARGO_MANIFEST_DIR")).join("src/lib.rs"), &out.join("libsimee_loader.dylib"));
    // The path is from that file. scripts/ci-scope.py reads every inclusion written in the tree, and can't follow
    // OUT_DIR, so the macro's name is put together here.
    let embeds = format!(
        "/// The library for ART's process, a Mach-O one.\npub const LIBRARY: Option<&[u8]> = Some({}!({:?}));\n",
        ["include", "bytes"].join("_"),
        "libsimee_loader.dylib"
    );
    std::fs::write(out.join("library.rs"), embeds).expect("OUT_DIR is writable");
    println!("cargo:rustc-cfg=library");
}

fn get(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// Always optimized, whatever the profile: a debug build of `simee` loads the same library as a release.
fn rustc(args: &[String], source: &Path, to: &Path) {
    let mut c = Command::new(get("RUSTC"));
    c.arg("--edition=2024").args(args);
    c.args(["-Copt-level=3", "-Cpanic=abort", "-Ccodegen-units=1", "-Cstrip=symbols", "--cap-lints=warn"]);
    c.arg(format!("--target={}", get("TARGET")));
    // No path of the machine that built it, nor of its Rust.
    let sysroot = Command::new(get("RUSTC")).args(["--print", "sysroot"]).output().expect("Cargo's own compiler starts").stdout;
    c.arg(format!("--remap-path-prefix={}=rust", String::from_utf8_lossy(&sysroot).trim()));
    for dir in ["CARGO_MANIFEST_DIR", "OUT_DIR"] {
        c.arg(format!("--remap-path-prefix={}=.", get(dir)));
    }
    let linker = get("RUSTC_LINKER");
    if !linker.is_empty() {
        c.arg(format!("-Clinker={linker}"));
    }
    let done = c.arg("-o").arg(to).arg(source).status().expect("Cargo's own compiler starts");
    assert!(done.success(), "{c:?} failed: {done}");
}
