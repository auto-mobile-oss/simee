//! The home-screen icon drag shim for iOS 27.2 (#1841), opt-in through `drag_and_drop`'s
//! `icon_drags`.
//!
//! iOS 27.2's SpringBoard pauses every home-screen icon view for one reason (bit `0x20`) and never
//! clears it, and `-[SBIconView canStartDrags]` is NO while a view is paused, so no touch drag moves
//! an icon (docs/research/icon-lift.md "The gate on iOS 27.2"). `native/icon_drag_shim.c` clears
//! that one bit after SpringBoard configures each icon view. `icon_drags: true` builds it with the
//! simulator SDK (cached by source hash, as the CarPlay shim is), stages it in the device's data
//! directory, puts it in the device launchd's `DYLD_INSERT_LIBRARIES` (keeping any other inserted
//! library) and restarts SpringBoard so it starts with it; `icon_drags: false` takes it out and
//! restarts SpringBoard again. Every process started while it is in launchd's environment loads
//! it, and it returns at once outside SpringBoard. A device's shutdown ends it (launchd's
//! environment doesn't outlive the boot).

use std::path::{Path, PathBuf};

use crate::launchd_env::{Launchctl, Library};

/// The shim's C source, compiled on demand.
pub(crate) const SOURCE: &str = include_str!("../native/icon_drag_shim.c");
/// The cache name its builds get (`sim_netshape::c_dylib`).
pub(crate) const BUILD_NAME: &str = "icon_drag_shim";
/// What the build links: the Objective-C runtime only.
pub(crate) const BUILD_FLAGS: &[&str] = &["-lobjc"];
/// Its file name wherever it is staged.
const SHIM_NAME: &str = "libsimee-icondrag.dylib";

/// The shim in launchd's `DYLD_INSERT_LIBRARIES`: any staged build of it, by file name.
const LIBRARY: Library = Library { what: "the icon drag shim", owned: sim_core::dyld::Owned::Name(SHIM_NAME) };

/// The prefix of a staged build's directory in `<data>/simee/`.
const STAGED_PREFIX: &str = "icondrag-";

/// Copies the built shim to `<data>/simee/icondrag-<hash>/libsimee-icondrag.dylib`, the path the
/// device inserts ([`crate::launchd_env::stage`]).
pub(crate) fn stage(data_dir: &Path, built: &Path) -> Result<PathBuf, String> {
    crate::launchd_env::stage(data_dir, built, STAGED_PREFIX, SHIM_NAME, LIBRARY.what)
}

/// Puts `shim` in (another build of it replaced in place) or, with `None`, takes it out, keeping
/// every other inserted library, and prunes staged builds no longer inserted. True when launchd's
/// environment changed, so SpringBoard must restart to load (or drop) it. The caller holds the
/// device's [`crate::launchd_env::hold`].
pub(crate) fn set(launchctl: &mut Launchctl<'_>, data_dir: &Path, shim: Option<&Path>) -> Result<bool, String> {
    match shim {
        Some(shim) => {
            let changed = crate::launchd_env::insert(launchctl, LIBRARY, &shim.display().to_string(), &[])?;
            crate::launchd_env::prune_staged(launchctl, data_dir, shim, STAGED_PREFIX);
            Ok(changed)
        }
        None => crate::launchd_env::remove(launchctl, LIBRARY, &[]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::launchd_env::tests::Launchd;

    const SHIM: &str = "/data/simee/icondrag-1/libsimee-icondrag.dylib";
    const CAMERA: &str = "/data/simee/camera-1/libsimee-camera.dylib";

    #[test]
    fn set_keeps_other_libraries_and_says_when_springboard_must_restart() {
        let data = Path::new("/nonexistent-simee-data");
        let mut d = Launchd::with_dyld(CAMERA);
        let run = |d: &mut Launchd, shim: Option<&Path>| set(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), data, shim);
        assert_eq!(run(&mut d, Some(Path::new(SHIM))), Ok(true));
        assert_eq!(d.dyld(), format!("{CAMERA}:{SHIM}"));
        // Already in: nothing changes, so no restart.
        assert_eq!(run(&mut d, Some(Path::new(SHIM))), Ok(false));
        // Out again: the camera's library stays, and SpringBoard must restart to drop it.
        assert_eq!(run(&mut d, None), Ok(true));
        assert_eq!(d.dyld(), CAMERA);
        // Never in: nothing to do.
        assert_eq!(run(&mut d, None), Ok(false));
        assert!(!d.calls.iter().any(|c| c[0] == "kill" || c[0] == "kickstart"), "{:?}", d.calls);
    }

    #[test]
    fn a_shim_dyld_refuses_is_never_inserted() {
        let mut d = Launchd { refuses: Some(SHIM_NAME), ..Default::default() };
        let e = set(&mut |a: &[String], e: &[(String, String)]| d.run(a, e), Path::new("/nonexistent"), Some(Path::new(SHIM)))
            .expect_err("refused");
        assert!(e.contains("icon drag shim") && e.contains("doesn't load"), "{e}");
        assert_eq!(d.dyld(), "");
    }

    // The staged path is the device's (a unix path); a Windows temp dir's `C:` is refused by design.
    #[cfg(unix)]
    #[test]
    fn stage_copies_to_a_stable_path_named_for_the_shim() {
        let dir = std::env::temp_dir().join(format!("simee-icondrag-stage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let built = dir.join("icon_drag_shim-0123.dylib");
        std::fs::write(&built, b"shim").expect("write");
        let staged = stage(&dir, &built).expect("stage");
        assert_eq!(staged.file_name().and_then(|n| n.to_str()), Some(SHIM_NAME));
        assert!(staged.parent().and_then(Path::file_name).is_some_and(|n| n.to_string_lossy().starts_with(STAGED_PREFIX)));
        assert_eq!(stage(&dir, &built).expect("again"), staged);
        std::fs::remove_dir_all(&dir).ok();
    }
}
