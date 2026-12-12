//! The device's filesystem: app containers, sizes, files, preferences and crash reports. Every
//! path is confined to the device's data directory.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// An app's containers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    pub bundle_id: String,
    /// Data container (Documents, Library, tmp), relative to the device data directory.
    pub data: Option<String>,
    /// Bundle container (the installed .app), relative to the device data directory.
    pub bundle: Option<String>,
    pub data_bytes: u64,
    pub bundle_bytes: u64,
}

/// One directory entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub bytes: u64,
}

/// Joins `rel` under `root`, refusing absolute paths and `..`.
pub fn confine(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = rel.trim_start_matches('/');
    let mut out = root.to_path_buf();
    for part in Path::new(rel).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err(format!("path escapes the device: {rel}")),
        }
    }
    Ok(out)
}

/// Total size of a file or directory tree (symlinks not followed).
pub fn size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path).map(|it| it.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0)
}

/// Lists a directory under the device data directory.
pub fn list(root: &Path, rel: &str) -> Result<Vec<Entry>, String> {
    let dir = confine(root, rel)?;
    let mut out: Vec<Entry> = fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|e| {
            let meta = e.metadata().ok();
            let is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
            Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                dir: is_dir,
                bytes: if is_dir { 0 } else { meta.map_or(0, |m| m.len()) },
            }
        })
        .collect();
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.cmp(&b.name)));
    Ok(out)
}

/// Reads a file under the device data directory.
pub fn read(root: &Path, rel: &str) -> Result<Vec<u8>, String> {
    let path = confine(root, rel)?;
    fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes a file under the device data directory, creating parent directories.
pub fn write(root: &Path, rel: &str, bytes: &[u8]) -> Result<(), String> {
    let path = confine(root, rel)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Removes a file or directory tree under the device data directory.
pub fn remove(root: &Path, rel: &str) -> Result<(), String> {
    let path = confine(root, rel)?;
    if path == root {
        return Err("refusing to remove the whole device".into());
    }
    let meta = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }.map_err(|e| format!("{}: {e}", path.display()))
}

fn containers(root: &Path, kind: &str, container_id: &dyn Fn(&Path) -> Option<String>) -> Vec<(String, PathBuf)> {
    let base = root.join("Containers").join(kind).join("Application");
    fs::read_dir(base).map(|it| it.flatten().filter_map(|e| Some((container_id(&e.path())?, e.path()))).collect()).unwrap_or_default()
}

/// Every app with a container, with sizes when `sizes` is set (slow for large devices).
/// `container_id` names the app a container directory belongs to (the identifier in its
/// `.com.apple.mobile_container_manager.metadata.plist`), or `None` to leave the directory out; the
/// caller reads the metadata in process, so listing spawns nothing per container (#2743).
pub fn apps(root: &Path, sizes: bool, container_id: impl Fn(&Path) -> Option<String>) -> Vec<App> {
    // Container paths are data, reported with `/` on every host (Windows would print `\`).
    let rel =
        |p: &Path| p.strip_prefix(root).unwrap_or(p).components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    let mut apps: Vec<App> = Vec::new();
    for (id, path) in containers(root, "Data", &container_id) {
        let data_bytes = if sizes { size(&path) } else { 0 };
        apps.push(App { bundle_id: id, data: Some(rel(&path)), data_bytes, ..App::default() });
    }
    for (id, path) in containers(root, "Bundle", &container_id) {
        let bundle_bytes = if sizes { size(&path) } else { 0 };
        match apps.iter_mut().find(|a| a.bundle_id == id) {
            Some(app) => {
                app.bundle = Some(rel(&path));
                app.bundle_bytes = bundle_bytes;
            }
            None => apps.push(App { bundle_id: id, bundle: Some(rel(&path)), bundle_bytes, ..App::default() }),
        }
    }
    apps.sort_by(|a, b| a.bundle_id.cmp(&b.bundle_id));
    apps
}

/// Whether `name` is a finished crash report's file: an `.ips` or `.crash`, not the hidden
/// `.<name>.ips` ReportCrash writes first and renames when done (#3188: `crash_app` named one that
/// was gone a moment later).
fn is_report_name(name: &str) -> bool {
    !name.starts_with('.') && (name.ends_with(".ips") || name.ends_with(".crash"))
}

/// Crash reports on the host that belong to the device, newest first.
pub fn crash_reports(udid: &str) -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    let dir = Path::new(&home).join("Library/Logs/DiagnosticReports");
    let mut found: Vec<(std::time::SystemTime, String)> = fs::read_dir(&dir)
        .map(|it| {
            it.flatten()
                .filter(|e| is_report_name(&e.file_name().to_string_lossy()))
                .filter(|e| fs::read_to_string(e.path()).is_ok_and(|t| t.contains(udid)))
                .map(|e| {
                    (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path().to_string_lossy().into_owned())
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_finished_reports_are_listed() {
        assert!(is_report_name("Maps-2026-12-11-234427.ips"));
        assert!(is_report_name("Demo_2026-12-11-101010_host.crash"));
        assert!(!is_report_name(".Maps-2026-12-11-234427.ips"), "ReportCrash's file in progress");
        assert!(!is_report_name("Maps.ips.tmp"));
        assert!(!is_report_name("ips"));
    }

    #[test]
    fn confine_rejects_escapes() {
        let root = Path::new("/dev-data");
        assert_eq!(confine(root, "Library/Preferences").ok(), Some(PathBuf::from("/dev-data/Library/Preferences")));
        assert_eq!(confine(root, "/Documents/./a").ok(), Some(PathBuf::from("/dev-data/Documents/a")));
        assert!(confine(root, "../etc").is_err());
        assert!(confine(root, "a/../../b").is_err());
    }

    #[test]
    fn list_read_write_remove_and_size() {
        let root = std::env::temp_dir().join(format!("sim-debug-test-{}", std::process::id()));
        fs::create_dir_all(&root).expect("tmp");
        write(&root, "a/b.txt", b"hello").expect("write");
        assert_eq!(read(&root, "a/b.txt").expect("read"), b"hello");
        assert_eq!(list(&root, "a").expect("list"), vec![Entry { name: "b.txt".into(), dir: false, bytes: 5 }]);
        assert_eq!(size(&root), 5);
        assert!(remove(&root, "").is_err());
        remove(&root, "a").expect("remove");
        assert!(list(&root, "").expect("list").is_empty());
        fs::remove_dir_all(root).ok();
    }

    #[test]
    fn apps_pairs_data_and_bundle_containers_by_the_callers_id() {
        let root = std::env::temp_dir().join(format!("sim-debug-apps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (kind, dir, id) in
            [("Data", "D1", "com.b"), ("Data", "D2", "com.a"), ("Bundle", "B1", "com.a"), ("Bundle", "B2", "com.c"), ("Data", "D3", "")]
        {
            write(&root, &format!("Containers/{kind}/Application/{dir}/id"), id.as_bytes()).expect("write");
        }
        let id = |dir: &Path| fs::read_to_string(dir.join("id")).ok().filter(|s| !s.is_empty());
        let got = apps(&root, true, id);
        let at = |k: &str, d: &str| Some(format!("Containers/{k}/Application/{d}"));
        assert_eq!(
            got,
            vec![
                App { bundle_id: "com.a".into(), data: at("Data", "D2"), bundle: at("Bundle", "B1"), data_bytes: 5, bundle_bytes: 5 },
                App { bundle_id: "com.b".into(), data: at("Data", "D1"), data_bytes: 5, ..App::default() },
                App { bundle_id: "com.c".into(), bundle: at("Bundle", "B2"), bundle_bytes: 5, ..App::default() },
            ],
            "a container whose id is None (D3) is left out"
        );
        assert!(apps(&root.join("missing"), false, id).is_empty());
        fs::remove_dir_all(root).ok();
    }
}
