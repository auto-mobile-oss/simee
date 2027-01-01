//! Leaves the comments and the indentation out of the shaders: they are a twentieth of what a page downloads for the
//! web player's 3D module. Every line stays a line, so a shader error names the source's own.

use std::path::Path;
use std::{env, fs, io};

fn main() -> io::Result<()> {
    println!("cargo::rerun-if-changed=src");
    let out = env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("cargo sets OUT_DIR"))?;
    for entry in fs::read_dir("src")? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "wgsl") {
            continue;
        }
        // WGSL has no strings, so `//` always starts a comment.
        let bare: String =
            fs::read_to_string(&path)?.lines().flat_map(|l| [l.split("//").next().unwrap_or_default().trim(), "\n"]).collect();
        fs::write(Path::new(&out).join(path.file_name().unwrap_or_default()), bare)?;
    }
    Ok(())
}
