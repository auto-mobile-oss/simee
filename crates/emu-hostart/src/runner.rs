//! The JUnit runner, as a checked-in dex: `runner/SimeeRunner.java` built by `runner/build.sh`
//! (javac, then D8, both pinned there). A dex of a few KB is the one binary this crate keeps, so a
//! host with no JDK runs tests; the test below fails while the source and its recorded SHA-256
//! disagree, which is what a change to the source without a rebuild looks like.

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// The dex.
pub const DEX: &[u8] = include_bytes!("../runner/SimeeRunner.dex");
/// The source it was built from, for the freshness test and for anyone reading a failure.
pub const SOURCE: &str = include_str!("../runner/SimeeRunner.java");
/// The recorded SHA-256 of [`SOURCE`] (written by `runner/build.sh`).
pub const SOURCE_SHA256: &str = include_str!("../runner/SimeeRunner.java.sha256");

/// Writes the dex into `dir` as `SimeeRunner.dex` and returns its path.
pub fn write(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("SimeeRunner.dex");
    std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
    std::fs::write(&path, DEX).map_err(Error::io(&path))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    #[test]
    fn the_dex_is_built_from_the_source_beside_it() {
        let sha: String = Sha256::digest(SOURCE.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(sha, SOURCE_SHA256.trim(), "SimeeRunner.java changed: run crates/emu-hostart/runner/build.sh and commit the dex");
    }

    /// layoutlib derives `ro.product.cpu.abilist` once, in `JNI_OnLoad`, right after it asks Java for
    /// `graphics_native_classes`; the runner sets the build.prop in answer to that (#4720). The dex
    /// names the question and the `System.props` field it answers through.
    #[test]
    fn the_runner_sets_build_properties_while_the_native_library_loads() {
        let has = |needle: &[u8]| DEX.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"graphics_native_classes") && has(b"props"), "the Seed answer is in the dex");
        assert!(SOURCE.contains("graphics_native_classes") && SOURCE.contains("loadNative(nativeLibs.get(0), props)"));
    }

    #[test]
    fn the_dex_is_a_dex_file_with_the_runner_class_in_it() {
        assert!(DEX.starts_with(b"dex\n03"), "magic: {:?}", &DEX[..8]);
        let has = |needle: &[u8]| DEX.windows(needle.len()).any(|w| w == needle);
        assert!(has(b"LSimeeRunner;") && has(b"--results"), "the runner's class and its flags");
        assert!(DEX.len() < 64 * 1024, "a runner is a few KB, not a library: {} bytes", DEX.len());
    }

    #[test]
    fn it_is_written_where_asked() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-runner");
        let p = write(&dir.join("a/b")).expect("writes");
        assert_eq!(std::fs::read(p).expect("read"), DEX);
    }
}
