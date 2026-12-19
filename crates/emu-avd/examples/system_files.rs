//! Copies files out of an Android system image's `system` partition (a GPT disk with `super`, a
//! GPT disk with `system`, or the filesystem itself, ext4 or EROFS) into a host directory.
//!
//! ```text
//! cargo run -p simee-emu-avd --example system_files -- <system.img> <out-dir> <path>...
//! ```
//!
//! Each path is absolute in the partition; a directory is copied recursively. Symbolic links and
//! special files are skipped. An APEX's `apex_payload.img` is the filesystem itself, so the same
//! command reads one (`scripts/host-art/extract-framework.sh` does both).

use std::fs::{self, File};
use std::path::Path;
use std::process::ExitCode;

enum Fs<'a> {
    Ext4(emu_ext4::read::Reader<'a>),
    Erofs(emu_ext4::erofs::Editor<'a>),
}

impl Fs<'_> {
    fn list(&self, path: &str) -> std::io::Result<Vec<String>> {
        match self {
            Fs::Ext4(r) => r.list(path),
            Fs::Erofs(r) => r.list(path),
        }
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Fs::Ext4(r) => r.read(path),
            Fs::Erofs(r) => r.read(path),
        }
    }
}

fn copy(fs: &Fs, path: &str, out: &Path, count: &mut usize) -> Result<(), String> {
    if let Ok(names) = fs.list(path) {
        fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
        for name in names {
            let child = format!("{}/{name}", path.trim_end_matches('/'));
            copy(fs, &child, &out.join(&name), count)?;
        }
        return Ok(());
    }
    match fs.read(path) {
        Ok(data) => {
            if let Some(dir) = out.parent() {
                fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            fs::write(out, data).map_err(|e| format!("{}: {e}", out.display()))?;
            *count += 1;
        }
        Err(e) => eprintln!("skipped {path}: {e}"),
    }
    Ok(())
}

fn run(args: &[String]) -> Result<usize, String> {
    let [img, out, paths @ ..] = args else {
        return Err("usage: system_files <system.img> <out-dir> <path>...".into());
    };
    let file = File::open(img).map_err(|e| format!("{img}: {e}"))?;
    let (off, len) = simee_emu_avd::debug_boot::system_partition(&file)?;
    let fs = if emu_ext4::erofs::is_erofs(&file, off).map_err(|e| e.to_string())? {
        // Read only: an empty free range, so nothing could be allocated.
        Fs::Erofs(emu_ext4::erofs::Editor::open(&file, off, len, 0..0).map_err(|e| e.to_string())?)
    } else {
        Fs::Ext4(emu_ext4::read::Reader::open(&file, off, len).map_err(|e| e.to_string())?)
    };
    let mut count = 0;
    for path in paths {
        copy(&fs, path, &Path::new(out).join(path.trim_start_matches('/')), &mut count)?;
    }
    Ok(count)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(n) => {
            eprintln!("{n} files");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("system_files: {e}");
            ExitCode::FAILURE
        }
    }
}
