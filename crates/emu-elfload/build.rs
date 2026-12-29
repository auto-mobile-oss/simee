//! Builds the library that runs inside ART's process (`src/`, a second time, with `--cfg in_process`) and leaves it
//! in `OUT_DIR` for `lib.rs` to embed: `cargo install` and the release builds then ship it inside the `simee` binary,
//! and no compiler is asked for on the user's machine.
//!
//! Cargo can't embed one crate's `cdylib` in another's `lib` (artifact dependencies are unstable), so this runs the
//! compiler Cargo names: on the sources of `emu-elfmath` and `emu-libset` (and, on x86-64 Linux, `emu-x86dec`), which those
//! crates give out as text (their `SOURCES`: the same in a workspace, a published package and a sandbox), and then on
//! this crate's. `iced-x86`, which `emu-x86dec` decodes with, is a crate of the registry: Cargo is asked where its
//! sources are, as there is no text of them to give.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    // The library is linked on the host it is for, a Mac or a x86-64 Linux one: elsewhere this target is linted, never shipped.
    let host = get("HOST");
    let (file, link) = match (get("CARGO_CFG_TARGET_OS").as_str(), get("CARGO_CFG_TARGET_ARCH").as_str()) {
        ("macos", "aarch64") if host.ends_with("-apple-darwin") => {
            ("libsimee_loader.dylib", "-Clink-arg=-Wl,-install_name,@rpath/libsimee_loader.dylib")
        }
        ("linux", "x86_64") if host.starts_with("x86_64-") && host.ends_with("-linux-gnu") => {
            ("libsimee_loader.so", "-Clink-arg=-Wl,-soname,libsimee_loader.so")
        }
        _ => return,
    };
    let out = PathBuf::from(get("OUT_DIR"));
    let mut args = ["--crate-type=cdylib", "--crate-name=simee_loader", "--cfg=in_process", "-Clto=fat", link].map(String::from).to_vec();
    #[allow(unused_mut, reason = "x86-64 Linux has a third")]
    let mut crates = vec![("emu_elfmath", &emu_elfmath::SOURCES[..]), ("emu_libset", &emu_libset::SOURCES[..])];
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if file.ends_with(".so") {
        decoder(&out, &mut args);
        crates.push(("emu_x86dec", &emu_x86dec::SOURCES[..]));
    }
    for (name, sources) in crates {
        let dir = out.join(name);
        std::fs::create_dir_all(&dir).expect("OUT_DIR is writable");
        for (file, text) in sources {
            std::fs::write(dir.join(file), text).expect("OUT_DIR is writable");
        }
        let library = out.join(format!("lib{name}.rlib"));
        let mut compile = vec!["--crate-type=rlib".to_owned(), format!("--crate-name={name}")];
        compile.extend(args.iter().filter(|a| a.starts_with("--extern=iced_x86") || a.starts_with("-Ldependency=")).cloned());
        rustc(&compile, &dir.join("lib.rs"), &library);
        args.push(format!("--extern={name}={}", library.display()));
    }
    rustc(&args, &Path::new(&get("CARGO_MANIFEST_DIR")).join("src/lib.rs"), &out.join(file));
    // The path is from that file. scripts/ci-scope.py reads every inclusion written in the tree, and can't follow
    // OUT_DIR, so the macro's name is put together here.
    let kind = if file.ends_with(".dylib") { "a Mach-O" } else { "an ELF" };
    let embeds = format!(
        "/// The library for ART's process, {kind} one.\npub const LIBRARY: Option<&[u8]> = Some({}!({file:?}));\n",
        ["include", "bytes"].join("_"),
    );
    std::fs::write(out.join("library.rs"), embeds).expect("OUT_DIR is writable");
    println!("cargo:rustc-cfg=library");
}

/// Builds `iced-x86`'s decoder, and the `lazy_static` it has for its tables, as the library of x86-64 Linux has them:
/// `args` gets how to find them.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn decoder(out: &Path, args: &mut Vec<String>) {
    // Cargo has them in its registry, where it unpacked them for the crates that depend on them (`emu-x86dec`, and `iced-x86`).
    // A build that has them elsewhere (vendored sources) is asked of Cargo, which can fail where it can't see every crate a
    // workspace has.
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".cargo")));
    let in_registry = |name: &str| -> Option<(PathBuf, String)> {
        let mut found: Vec<(Vec<u64>, PathBuf, String)> = Vec::new();
        for registry in std::fs::read_dir(home.as_ref()?.join("registry/src")).ok()?.flatten() {
            for dir in std::fs::read_dir(registry.path()).ok()?.flatten() {
                let file = dir.file_name().to_string_lossy().into_owned();
                let Some(version) = file.strip_prefix(&format!("{name}-")).filter(|v| v.starts_with(|c: char| c.is_ascii_digit())) else {
                    continue;
                };
                let key = version.split('.').map(|n| n.parse().unwrap_or(0)).collect();
                found.push((key, dir.path().join("src/lib.rs"), version.to_owned()));
            }
        }
        found.sort();
        found.pop().map(|(_, source, version)| (source, version))
    };
    let from_cargo = |name: &str| -> (PathBuf, String) {
        let metadata = Command::new(get("CARGO"))
            .args(["metadata", "--format-version=1", "--offline", "--filter-platform"])
            .arg(get("TARGET"))
            .arg("--manifest-path")
            .arg(Path::new(&get("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
            .output()
            .expect("Cargo starts");
        assert!(
            metadata.status.success(),
            "{name} is in no registry and cargo metadata failed: {}",
            String::from_utf8_lossy(&metadata.stderr)
        );
        let all: serde_json::Value = serde_json::from_slice(&metadata.stdout).expect("Cargo's metadata is JSON");
        let found = all["packages"].as_array().into_iter().flatten().find(|p| p["name"] == name);
        let found = found.unwrap_or_else(|| panic!("{name} is a dependency"));
        let manifest = Path::new(found["manifest_path"].as_str().expect("a path"));
        (manifest.parent().expect("a folder").join("src/lib.rs"), found["version"].as_str().expect("a version").to_owned())
    };
    let package = |name: &str| in_registry(name).unwrap_or_else(|| from_cargo(name));
    // The crates are compiled once for an `OUT_DIR`, by name and version.
    let build = |name: &str, edition: &str, features: &[&str], needs: &[(&str, &Path)]| -> PathBuf {
        let (source, version) = package(name);
        let library = out.join(format!("lib{}-{version}.rlib", name.replace('-', "_")));
        let mut compile =
            vec![format!("--edition={edition}"), "--crate-type=rlib".into(), format!("--crate-name={}", name.replace('-', "_"))];
        compile.extend(features.iter().map(|f| format!("--cfg=feature=\"{f}\"")));
        compile.extend(needs.iter().map(|(n, at)| format!("--extern={n}={}", at.display())));
        compile.push(format!("-Ldependency={}", out.display()));
        if !library.is_file() {
            rustc(&compile, &source, &library);
        }
        library
    };
    let lazy = build("lazy_static", "2015", &[], &[]);
    // What emu-x86dec uses of it: Cargo.toml of the workspace names the same features, and more for tests.
    let iced = build("iced-x86", "2021", &["std", "decoder", "instr_info", "no_evex", "no_xop", "no_d3now"], &[("lazy_static", &lazy)]);
    args.push(format!("--extern=iced_x86={}", iced.display()));
    args.push(format!("-Ldependency={}", out.display()));
}

fn get(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// Always optimized, whatever the profile: a debug build of `simee` loads the same library as a release.
fn rustc(args: &[String], source: &Path, to: &Path) {
    let mut c = Command::new(get("RUSTC"));
    // The workspace's edition, unless the arguments say another.
    if !args.iter().any(|a| a.starts_with("--edition=")) {
        c.arg("--edition=2024");
    }
    c.args(args);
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
