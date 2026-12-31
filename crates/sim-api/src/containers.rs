//! An iOS app's containers on the host: the identifier a container's metadata names, the container
//! of an app or group, and the app groups an app is entitled to.

use std::path::{Path, PathBuf};

/// A container's metadata file on iOS.
pub(crate) const METADATA: &str = ".com.apple.mobile_container_manager.metadata.plist";

/// The identifier a container's metadata names, read in process (no `plutil`).
pub(crate) fn container_id(dir: &Path) -> Option<String> {
    let bytes = std::fs::read(dir.join(METADATA)).ok()?;
    crate::prefs::plist::decode(&bytes).ok()?.get("MCMMetadataIdentifier")?.as_str().map(str::to_owned)
}

/// The directory under `base` whose container metadata names `id`.
pub(crate) fn find_container(base: &Path, id: &str) -> Option<PathBuf> {
    std::fs::read_dir(base).ok()?.flatten().map(|e| e.path()).find(|dir| container_id(dir).as_deref() == Some(id))
}

/// The app groups the app in `bundle` (its bundle container) is entitled to.
pub(crate) fn groups_of(bundle: &Path) -> Vec<String> {
    let Some(app) =
        std::fs::read_dir(bundle).ok().and_then(|it| it.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "app")))
    else {
        return Vec::new();
    };
    let named = std::fs::read(app.join("Info.plist"))
        .ok()
        .and_then(|b| crate::prefs::plist::decode(&b).ok()?.get("CFBundleExecutable")?.as_str().map(str::to_owned));
    let Some(name) = named.or_else(|| Some(app.file_stem()?.to_string_lossy().into_owned())) else { return Vec::new() };
    std::fs::read(app.join(name)).map(|b| crate::prefs::ios::entitled_groups(&b)).unwrap_or_default()
}
