use super::*;
use crate::ios::Runtime;
use std::cell::{Cell, RefCell};
use std::os::unix::fs::symlink;

const RUNTIME: &str = "com.apple.CoreSimulator.SimRuntime.iOS-26-1";
const TYPE: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
const ID: &str = "com.example.demo";

fn scratch(tag: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("sim-bundle-app-ios-{tag}"))
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
    fs::write(&p, bytes).expect("write");
}

/// A device set in a directory, as CoreSimulator lays devices out: `<root>/<udid>/data`.
struct Fake {
    root: PathBuf,
    devices: RefCell<Vec<Simulator>>,
    version: String,
}

impl Fake {
    fn new(root: &Path, version: &str) -> Fake {
        Fake { root: root.into(), devices: RefCell::default(), version: version.into() }
    }

    fn add(&self, udid: &str, shut_down: bool) -> Simulator {
        let d = Simulator {
            udid: udid.into(),
            name: format!("phone-{udid}"),
            shut_down,
            state: if shut_down { "Shutdown" } else { "Booted" }.into(),
            device_type: TYPE.into(),
            runtime: RUNTIME.into(),
            form_factor: Some("phone".into()),
            data_dir: self.root.join(udid).join("data"),
        };
        fs::create_dir_all(&d.data_dir).expect("data dir");
        self.devices.borrow_mut().push(d.clone());
        d
    }
}

impl Service for Fake {
    fn device(&self, udid: &str) -> std::result::Result<Simulator, String> {
        self.devices.borrow().iter().find(|d| d.udid == udid).cloned().ok_or_else(|| format!("no device matches `{udid}`"))
    }
    fn names(&self) -> std::result::Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn runtimes(&self) -> std::result::Result<Vec<Runtime>, String> {
        Ok(vec![Runtime {
            identifier: RUNTIME.into(),
            name: "iOS".into(),
            version: self.version.clone(),
            build: "23B80".into(),
            available: true,
        }])
    }
    fn create(&self, _: &str, _: &str, _: &Runtime) -> std::result::Result<Simulator, String> {
        Err("not used".into())
    }
    fn delete(&self, _: &str) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// A host whose containers' metadata files hold the identifier as text, whose `.app`s name their
/// groups in a `groups` file beside them, and whose installs and first launches are recorded.
struct Hosted {
    data: PathBuf,
    log: RefCell<Vec<String>>,
    next: Cell<u32>,
    fail_install: bool,
}

impl Hosted {
    fn new(data: &Path) -> Hosted {
        Hosted { data: data.into(), log: RefCell::default(), next: Cell::new(0), fail_install: false }
    }
    fn uuid(&self) -> String {
        self.next.set(self.next.get() + 1);
        format!("NEW-{}", self.next.get())
    }
}

impl Host for Hosted {
    fn container_id(&self, dir: &Path) -> Option<String> {
        fs::read_to_string(dir.join(METADATA)).ok().map(|s| s.trim().to_owned())
    }
    fn entitled_groups(&self, bundle: &Path) -> Vec<String> {
        let Some(app) = app_in(bundle) else { return Vec::new() };
        fs::read_to_string(app.join("groups")).map(|s| s.lines().map(str::to_owned).collect()).unwrap_or_default()
    }
    fn version(&self, app: &Path) -> (Option<String>, Option<String>) {
        let v = fs::read_to_string(app.join("version")).unwrap_or_default();
        let mut it = v.trim().splitn(2, ' ');
        (it.next().map(str::to_owned), it.next().map(str::to_owned))
    }
    fn install(&self, _: &str, app: &Path) -> std::result::Result<(), String> {
        if self.fail_install {
            return Err("simctl install failed".into());
        }
        self.log.borrow_mut().push(format!("install {}", app.file_name().and_then(|n| n.to_str()).unwrap_or("")));
        let dest = self.data.join("Containers/Bundle/Application").join(self.uuid());
        let name = app.file_name().expect("name");
        copy(app, &dest.join(name));
        fs::write(dest.join(METADATA), ID).expect("metadata");
        Ok(())
    }
    fn ensure_data(&self, _: &str, id: &str) -> std::result::Result<(), String> {
        self.log.borrow_mut().push("ensure_data".into());
        let dest = self.data.join("Containers/Data/Application").join(self.uuid());
        fs::create_dir_all(&dest).expect("data container");
        fs::write(dest.join(METADATA), id).expect("metadata");
        Ok(())
    }
    fn terminate(&self, _: &str, _: &str) -> std::result::Result<(), String> {
        self.log.borrow_mut().push("terminate".into());
        Ok(())
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("dir");
    for e in fs::read_dir(from).expect("read").flatten() {
        let p = e.path();
        if p.is_dir() { copy(&p, &to.join(e.file_name())) } else { fs::copy(&p, to.join(e.file_name())).map(|_| ()).expect("copy") }
    }
}

/// The source device: the app (binary, data, a group) and another app that must stay out.
fn populate(data: &Path) {
    let b = "Containers/Bundle/Application/B1";
    put(data, &format!("{b}/Demo.app/Demo"), b"\xcf\xfa\xed\xfe binary");
    put(data, &format!("{b}/Demo.app/groups"), b"group.com.example.shared\n");
    put(data, &format!("{b}/Demo.app/version"), b"1.2 45");
    put(data, &format!("{b}/{METADATA}"), ID.as_bytes());
    let a = "Containers/Data/Application/A1";
    put(data, &format!("{a}/Documents/notes.txt"), b"signed in as ada");
    put(data, &format!("{a}/Library/Preferences/{ID}.plist"), b"token=abc");
    put(data, &format!("{a}/Library/Application Support/db.sqlite"), b"rows");
    put(data, &format!("{a}/Library/Caches/img.png"), b"cached");
    put(data, &format!("{a}/tmp/part"), b"tmp");
    put(data, &format!("{a}/{METADATA}"), ID.as_bytes());
    put(data, "Containers/Shared/AppGroup/G1/shared.txt", b"group data");
    put(data, &format!("Containers/Shared/AppGroup/G1/{METADATA}"), b"group.com.example.shared");
    put(data, "Containers/Data/Application/OTHER/Documents/theirs.txt", b"another app");
    put(data, &format!("Containers/Data/Application/OTHER/{METADATA}"), b"com.example.other");
    symlink("/Users/someone/secret", data.join(a).join("Documents/host")).expect("host link");
    symlink("notes.txt", data.join(a).join("Documents/alias")).expect("inside link");
}

struct World {
    root: sim_core::scratch::Scratch,
    svc: Fake,
    src: Simulator,
    host: Hosted,
}

fn world(tag: &str) -> World {
    let root = scratch(tag);
    let svc = Fake::new(&root, "26.1");
    let src = svc.add("SRC", false);
    populate(&src.data_dir);
    let host = Hosted::new(&src.data_dir);
    World { root, svc, src, host }
}

fn include(items: &[&str]) -> Include {
    let items: Vec<String> = items.iter().map(|s| (*s).to_owned()).collect();
    Include::parse(Some(&items), Platform::Ios).expect("include")
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn exists(root: &Path, rel: &str) -> bool {
    fs::symlink_metadata(root.join(rel)).is_ok()
}

#[test]
fn an_app_goes_to_a_fresh_device_with_its_own_containers() {
    let w = world("round");
    let to = w.root.join("demo.tar");
    let ex = export(&w.svc, &w.host, "SRC", ID, include(&["binary", "data"]), &to, &Options::default()).expect("export");
    let info = ex.manifest.app.clone().expect("app info");
    assert_eq!((info.id.as_str(), info.version.as_deref(), info.build.as_deref()), (ID, Some("1.2"), Some("45")));
    let kinds: Vec<PartKind> = info.parts.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, vec![PartKind::Binary, PartKind::Data, PartKind::Group]);
    assert!(
        ex.manifest.disks.iter().all(|d| !d.path.contains("OTHER") && !d.path.ends_with(METADATA)),
        "another app's files and the device's metadata stay out"
    );
    assert!(ex.manifest.secrets.iter().any(|s| s.item.contains("Data/Application") && s.excludable));
    assert!(ex.manifest.dropped.iter().any(|d| d.contains("host") && d.contains("symlink")), "{:?}", ex.manifest.dropped);

    // A fresh booted device: no app, no containers.
    let dest = w.svc.add("DST", false);
    let host = Hosted::new(&dest.data_dir);
    // The group's container exists there already, as the app's first launch would make it.
    put(&dest.data_dir, "Containers/Shared/AppGroup/DG/stale.txt", b"old");
    put(&dest.data_dir, &format!("Containers/Shared/AppGroup/DG/{METADATA}"), b"group.com.example.shared");
    let done = import(&w.svc, &host, Reader::open(&to).expect("open"), "DST").expect("import");
    assert!(done.installed);
    assert_eq!(done.applied, vec!["binary", "data", "group group.com.example.shared"]);
    assert_eq!(*host.log.borrow(), vec!["install Demo.app", "terminate", "ensure_data"]);

    let d = &dest.data_dir;
    let data = "Containers/Data/Application/NEW-2";
    assert_eq!(read(d, &format!("{data}/Documents/notes.txt")), "signed in as ada");
    assert_eq!(read(d, &format!("{data}/Library/Preferences/{ID}.plist")), "token=abc");
    assert_eq!(read(d, &format!("{data}/{METADATA}")), ID, "the destination's own metadata");
    assert!(!exists(d, &format!("{data}/Library/Caches/img.png")), "caches stay out");
    assert!(!exists(d, &format!("{data}/Documents/host")), "a link to the host never arrives");
    assert_eq!(fs::read_link(d.join(format!("{data}/Documents/alias"))).expect("link").to_str(), Some("notes.txt"));
    assert_eq!(read(d, "Containers/Shared/AppGroup/DG/shared.txt"), "group data");
    assert!(!exists(d, "Containers/Shared/AppGroup/DG/stale.txt"), "the group container is replaced");
    assert!(!w.root.join("DST/.simee-app-import.partial").exists(), "staging is removed");
    assert!(!exists(&w.src.data_dir, "Containers/Bundle/Application/NEW-1"), "the source isn't touched");
    assert!(exists(d, "Containers/Bundle/Application/NEW-1/Demo.app/Demo"));
}

#[test]
fn an_import_replaces_the_data_container_and_keeps_its_metadata() {
    let w = world("replace");
    let to = w.root.join("demo");
    export(&w.svc, &w.host, "SRC", ID, include(&["data"]), &to, &Options::default()).expect("export");
    let dest = w.svc.add("DST", false);
    let host = Hosted::new(&dest.data_dir);
    put(&dest.data_dir, "Containers/Bundle/Application/DB/Demo.app/groups", b"");
    put(&dest.data_dir, &format!("Containers/Bundle/Application/DB/{METADATA}"), ID.as_bytes());
    put(&dest.data_dir, "Containers/Data/Application/DD/Documents/stale.txt", b"old state");
    put(&dest.data_dir, &format!("Containers/Data/Application/DD/{METADATA}"), ID.as_bytes());
    let done = import(&w.svc, &host, Reader::open(&to).expect("open"), "DST").expect("import");
    assert!(!done.installed, "no binary in the bundle, none installed");
    assert_eq!(*host.log.borrow(), vec!["terminate"], "the app was stopped, and its container already existed");
    let d = &dest.data_dir;
    assert!(!exists(d, "Containers/Data/Application/DD/Documents/stale.txt"));
    assert_eq!(read(d, "Containers/Data/Application/DD/Documents/notes.txt"), "signed in as ada");
    assert_eq!(read(d, &format!("Containers/Data/Application/DD/{METADATA}")), ID);
    assert!(done.skipped.iter().all(|s| s.contains("group")), "{:?}", done.skipped);
}

#[test]
fn preferences_alone_are_laid_over_what_is_there() {
    let w = world("prefs");
    let to = w.root.join("prefs.tar");
    let ex = export(&w.svc, &w.host, "SRC", ID, include(&["prefs"]), &to, &Options::default()).expect("export");
    let paths: Vec<&str> = ex.manifest.disks.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, vec![format!("data/Containers/Data/Application/A1/Library/Preferences/{ID}.plist")]);
    // The app's version is read from its installed bundle, though the bundle isn't exported (#4202).
    let info = ex.manifest.app.as_ref().expect("app info");
    assert_eq!((info.version.as_deref(), info.build.as_deref()), (Some("1.2"), Some("45")));
    assert_eq!(info.parts.iter().map(|p| p.kind).collect::<Vec<_>>(), vec![PartKind::Prefs]);
    let dest = w.svc.add("DST", false);
    let host = Hosted::new(&dest.data_dir);
    put(&dest.data_dir, "Containers/Bundle/Application/DB/Demo.app/Demo", b"x");
    put(&dest.data_dir, &format!("Containers/Bundle/Application/DB/{METADATA}"), ID.as_bytes());
    put(&dest.data_dir, "Containers/Data/Application/DD/Documents/mine.txt", b"kept");
    put(&dest.data_dir, &format!("Containers/Data/Application/DD/{METADATA}"), ID.as_bytes());
    import(&w.svc, &host, Reader::open(&to).expect("open"), "DST").expect("import");
    let d = &dest.data_dir;
    assert_eq!(read(d, "Containers/Data/Application/DD/Documents/mine.txt"), "kept");
    assert_eq!(read(d, &format!("Containers/Data/Application/DD/Library/Preferences/{ID}.plist")), "token=abc");
}

#[test]
fn what_cant_be_done_is_refused_before_anything_is_written() {
    let w = world("refuse");
    let to = w.root.join("demo.tar");
    export(&w.svc, &w.host, "SRC", ID, include(&["binary", "data"]), &to, &Options::default()).expect("export");
    let err = |r: Result<Imported>| r.expect_err("refused").to_string();

    // A shut-down device can't install.
    let off = w.svc.add("OFF", true);
    let host = Hosted::new(&off.data_dir);
    assert!(err(import(&w.svc, &host, Reader::open(&to).expect("open"), "OFF")).contains("must be booted"));
    assert!(
        fs::read_dir(off.data_dir.parent().expect("dir")).expect("dir").flatten().all(|e| e.file_name() != ".simee-app-import.partial")
    );

    // An older iOS than the export's.
    let old = Fake::new(&w.root.join("old"), "25.0");
    let dev = old.add("OLD", false);
    let host = Hosted::new(&dev.data_dir);
    assert!(err(import(&old, &host, Reader::open(&to).expect("open"), "OLD")).contains("iOS 26.1 or newer"));

    // The install itself fails: nothing else is touched.
    let dst = w.svc.add("DST", false);
    let mut host = Hosted::new(&dst.data_dir);
    host.fail_install = true;
    assert!(err(import(&w.svc, &host, Reader::open(&to).expect("open"), "DST")).contains("simctl install failed"));
    assert!(!exists(&dst.data_dir, "Containers/Data"), "no container was made");

    // An app the device doesn't have and a bundle with no binary.
    let data_only = w.root.join("data-only");
    export(&w.svc, &w.host, "SRC", ID, include(&["data"]), &data_only, &Options::default()).expect("export");
    let host = Hosted::new(&dst.data_dir);
    assert!(err(import(&w.svc, &host, Reader::open(&data_only).expect("open"), "DST")).contains("isn't installed"));

    // Not installed at the source.
    let missing = export(&w.svc, &w.host, "SRC", "com.example.nope", include(&["data"]), &w.root.join("n.tar"), &Options::default());
    assert!(missing.expect_err("missing").to_string().contains("isn't installed"));
}

#[test]
fn a_system_app_exports_its_data_and_says_it_has_no_binary() {
    let w = world("system");
    // The app has data but no bundle container here.
    fs::remove_dir_all(w.src.data_dir.join("Containers/Bundle")).expect("rm");
    let ex = export(&w.svc, &w.host, "SRC", ID, include(&["binary", "data"]), &w.root.join("s.tar"), &Options::default()).expect("export");
    let kinds: Vec<PartKind> = ex.manifest.app.as_ref().expect("app").parts.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, vec![PartKind::Data]);
    assert!(ex.manifest.dropped.iter().any(|d| d.contains("part of the runtime")), "{:?}", ex.manifest.dropped);
    let only = export(&w.svc, &w.host, "SRC", ID, include(&["binary"]), &w.root.join("b.tar"), &Options::default());
    assert!(only.expect_err("nothing").to_string().contains("nothing to export"));
}

#[test]
fn a_device_bundle_or_a_bundle_with_foreign_paths_is_not_an_app() {
    let w = world("foreign");
    let to = w.root.join("demo.tar");
    export(&w.svc, &w.host, "SRC", ID, include(&["data"]), &to, &Options::default()).expect("export");
    let mut m = Reader::open(&to).expect("open").manifest().clone();
    m.app = None;
    assert!(app::app_of(&m, Platform::Ios).expect_err("device").to_string().contains("whole device's"));
    // Containers are found by their metadata, never by a path the bundle names.
    let found = find(&w.host, &w.src.data_dir, ID);
    assert_eq!(found.data.as_deref(), Some(w.src.data_dir.join("Containers/Data/Application/A1").as_path()));
    assert_eq!(found.groups.len(), 1);
    assert_eq!(
        find(&w.host, &w.src.data_dir, "com.example.other").data.as_deref(),
        Some(w.src.data_dir.join("Containers/Data/Application/OTHER").as_path())
    );
}

fn part_at(path: &str) -> Part {
    Part { kind: PartKind::Data, path: path.into(), layout: Layout::Tree, name: None, files: 0, bytes: 0 }
}

fn dir(path: &str) -> Entry {
    Entry { path: path.into(), kind: EntryKind::Dir, mode: Some(0o755), target: None }
}

#[test]
fn a_part_path_that_is_not_a_plain_container_directory_is_refused() {
    let good = "data/Containers/Data/Application/A1";
    assert!(check_part(&part_at(good), &[dir(good)]).is_ok());
    for bad in [
        "data/Containers/../../../etc",
        "data/Containers/Data/../../../..",
        "/etc",
        "/data/Containers/Data/Application/A1",
        "data/Containers/./Data",
        "data/Containers//Data",
        "data\\Containers\\Data",
        "data/Containers/Data/\u{200b}A1",
        "data/Library",
        "",
    ] {
        let why = check_part(&part_at(bad), &[dir(bad), dir(good)]).expect_err(bad).to_string();
        assert!(why.contains("which"), "{bad}: {why}");
    }
    // Not in the tree as a directory, or a file there.
    assert!(check_part(&part_at(good), &[]).expect_err("absent").to_string().contains("isn't a directory the bundle holds"));
    let file = Entry { kind: EntryKind::File, ..dir(good) };
    assert!(check_part(&part_at(good), &[file]).is_err());
    // A symlink as the part, or above it.
    let link = |p: &str| Entry { path: p.into(), kind: EntryKind::Symlink, mode: None, target: Some("../../..".into()) };
    assert!(check_part(&part_at(good), &[dir(good), link(good)]).expect_err("link").to_string().contains("symlink"));
    assert!(check_part(&part_at(good), &[dir(good), link("data/Containers/Data")]).expect_err("above").to_string().contains("symlink"));
    // Not a tree part.
    let tar = Part { layout: Layout::Tar, ..part_at(good) };
    assert!(check_part(&tar, &[dir(good)]).is_err());
}

#[test]
fn an_import_of_a_forged_part_path_moves_nothing_from_the_host() {
    let w = world("forged");
    let ex = export(&w.svc, &w.host, "SRC", ID, include(&["data"]), &w.root.join("good.tar"), &Options::default()).expect("export");
    // The same files and tree, the data part's path pointed out of the containers through `..`.
    let mut m = ex.manifest.clone();
    m.app.as_mut().expect("app").parts[0].path = "data/Containers/../../../outside".into();
    m.app.as_mut().expect("app").parts[0].files = 0;
    let disks = m.disks.iter().map(|d| (d.path.clone(), w.src.data_dir.join(d.path.strip_prefix("data/").expect("data/")))).collect();
    let to = w.root.join("forged.tar");
    app::export(m, &Contents { disks, files: Vec::new() }, &to, &Options::default()).expect("forged bundle");
    let dest = w.svc.add("DST", false);
    put(&w.root, "outside/host-secret.txt", b"host file");
    put(&dest.data_dir, "Containers/Data/Application/DD/Documents/mine.txt", b"kept");
    put(&dest.data_dir, &format!("Containers/Data/Application/DD/{METADATA}"), ID.as_bytes());
    let host = Hosted::new(&dest.data_dir);
    let err = import(&w.svc, &host, Reader::open(&to).expect("open"), "DST").expect_err("refused").to_string();
    assert!(err.contains("isn't a normal relative path"), "{err}");
    assert!(w.root.join("outside/host-secret.txt").exists(), "the host file is still where it was");
    assert_eq!(read(&dest.data_dir, "Containers/Data/Application/DD/Documents/mine.txt"), "kept", "nothing was replaced");
    assert!(host.log.borrow().is_empty(), "the app wasn't touched: {:?}", host.log.borrow());
}
