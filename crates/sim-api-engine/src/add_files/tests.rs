use super::*;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const PDF: &[u8] = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n1 0 obj\n<<>>\nendobj\n%%EOF\n";
const TXT: &[u8] = b"hello from simee\n";
const DOCX: &[u8] = b"PK\x03\x04\x14\0\x06\0\x08\0\0\0!\0";

/// A scratch directory of host files, removed on drop.
struct Files(sim_core::scratch::Scratch);

impl Files {
    fn new(tag: &str) -> Files {
        Files(sim_core::scratch::Scratch::new(&format!("sa-files-{tag}")))
    }
    fn put(&self, name: &str, bytes: &[u8]) -> String {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).expect("write");
        p.display().to_string()
    }
}

/// A guest: shared storage as a map of path to bytes, a media store that indexes what is scanned
/// (or, with `fuse`, what is pushed), and the commands it ran.
#[derive(Default)]
struct Guest {
    sdk: u32,
    files: RefCell<BTreeMap<String, Vec<u8>>>,
    store: RefCell<Vec<String>>,
    ran: RefCell<Vec<String>>,
    fuse: bool,
    call_refused: bool,
}

impl Guest {
    fn index(&self, path: &str) {
        self.store.borrow_mut().push(path.replace("/sdcard/", "/storage/emulated/0/"));
    }

    fn row(&self, clause: &str) -> Option<usize> {
        let exact = clause.strip_prefix("_data = '")?.trim_end_matches('\'');
        self.store.borrow().iter().position(|p| p.eq_ignore_ascii_case(exact))
    }
}

impl Shell for Guest {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        let line = argv.join(" ");
        self.ran.borrow_mut().push(line.clone());
        Ok(match argv.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["getprop", "ro.build.version.sdk"] => (format!("{}\n", self.sdk), Some(0)),
            ["ls", "-1", dir] => {
                let prefix = format!("{dir}/");
                let names: Vec<String> = self.files.borrow().keys().filter_map(|k| k.strip_prefix(&prefix).map(str::to_owned)).collect();
                if names.is_empty() {
                    (format!("ls: {dir}: No such file or directory\n"), Some(1))
                } else {
                    (names.join("\n") + "\n", Some(0))
                }
            }
            ["content", "call", .., "--arg", path] => {
                if self.call_refused {
                    ("Error while accessing provider:media\njava.lang.SecurityException: nope\n".into(), Some(1))
                } else {
                    self.index(path);
                    ("Result: Bundle[{_data=content://media/external_primary/file/9}]\n".into(), Some(0))
                }
            }
            ["content", "query", .., "--where", clause] => match self.row(clause) {
                Some(i) => (format!("Row: 0 _id={}\n", 100 + i), Some(0)),
                None => ("No result found.\n".into(), Some(0)),
            },
            _ => (format!("fake guest: {line}\n"), Some(1)),
        })
    }
}

impl Target for Guest {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        let bytes = std::fs::read(local).map_err(|e| e.to_string())?;
        self.ran.borrow_mut().push(format!("push {remote}"));
        self.files.borrow_mut().insert(remote.to_owned(), bytes);
        if self.fuse {
            self.index(remote);
        }
        Ok(())
    }
}

/// simee's guest agent over the same guest: the provider's call and query as the agent answers
/// them, and the requests it was sent.
struct FakeAgent<'a> {
    guest: &'a Guest,
    asked: RefCell<Vec<Value>>,
}

impl Agent for FakeAgent<'_> {
    fn request(&self, req: &Value) -> Result<Value, String> {
        self.asked.borrow_mut().push(req.clone());
        match req["action"].as_str() {
            Some("call") if self.guest.call_refused => Err("call: java.lang.SecurityException: nope".into()),
            Some("call") => {
                self.guest.index(req["arg"].as_str().unwrap_or_default());
                Ok(json!({"result": "Bundle[{_data=content://media/external_primary/file/9}]"}))
            }
            Some("query") => {
                let rows = match self.guest.row(req["where"].as_str().unwrap_or_default()) {
                    Some(i) => vec![json!([(100 + i).to_string()])],
                    None => Vec::new(),
                };
                Ok(json!({"columns": ["_id"], "rows": rows}))
            }
            other => Err(format!("fake agent: {other:?}")),
        }
    }
}

/// A clock that moves only when slept on.
struct Fake(RefCell<Instant>);

impl Default for Fake {
    fn default() -> Self {
        Fake(RefCell::new(Instant::now()))
    }
}

impl Clock for Fake {
    fn now(&self) -> Instant {
        *self.0.borrow()
    }
    fn sleep(&self, d: Duration) {
        *self.0.borrow_mut() += d;
    }
}

fn stock(g: &Guest, p: Value) -> Result<Value, String> {
    add(g, Some(g.sdk), &host_documents(&p)?, location(&p)?, crate::android_media::replace(&p)?, &Fake::default())
}

fn native(g: &Guest, p: Value) -> (Result<Value, String>, Vec<Value>) {
    let t = AgentTarget { adb: g, agent: FakeAgent { guest: g, asked: RefCell::new(Vec::new()) } };
    let r = host_documents(&p).and_then(|files| add(&t, Some(g.sdk), &files, location(&p)?, false, &Fake::default()));
    (r, t.agent.asked.into_inner())
}

impl Shell for &Guest {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        (*self).run(argv)
    }
}

impl Target for &Guest {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        (*self).push(local, remote)
    }
}

#[test]
fn add_files_is_on_both_platforms_with_its_backends() {
    assert_eq!(crate::platforms("add_files"), Platform::ALL);
    let help = crate::backend::help("add_files").expect("declared");
    assert_eq!(help["android"]["native"]["since"], 30);
    assert_eq!(help["ios"]["stock"], "missing");
}

#[test]
fn a_pdf_and_a_text_file_land_in_download_and_the_media_store() {
    let f = Files::new("stock");
    let (a, b) = (f.put("Quarterly Report.pdf", PDF), f.put("notes.txt", TXT));
    let g = Guest { sdk: 34, ..Guest::default() };
    let r = stock(&g, json!({"paths": [a, b]})).expect("add");
    assert_eq!((r["location"].as_str(), r["directory"].as_str()), (Some("downloads"), Some("/sdcard/Download")));
    let added = r["added"].as_array().expect("added");
    assert_eq!(added[0]["device_path"], "/sdcard/Download/Quarterly_Report.pdf");
    assert_eq!((added[0]["mime"].as_str(), added[1]["mime"].as_str()), (Some("application/pdf"), Some("text/plain")));
    assert_eq!(added[1]["format"], "text");
    assert!(added.iter().all(|a| a["indexed"] == true && a["uri"].as_str().is_some_and(|u| u.starts_with("content://media/"))));
    assert_eq!(g.files.borrow().get("/sdcard/Download/notes.txt").map(Vec::as_slice), Some(TXT));
    assert!(r["note"].as_str().expect("note").contains("ACTION_OPEN_DOCUMENT"), "{r}");
    // Stock reads the store with `content`, by the exact path.
    assert!(g.ran.borrow().iter().any(|l| l.ends_with("--where _data = '/storage/emulated/0/Download/notes.txt'")), "{:?}", g.ran.borrow());
}

#[test]
fn documents_go_to_the_documents_directory_and_replace_nothing() {
    let f = Files::new("docs");
    let a = f.put("letter.docx", DOCX);
    let g = Guest { sdk: 33, ..Guest::default() };
    g.files.borrow_mut().insert("/sdcard/Documents/Letter.docx".into(), b"theirs".to_vec());
    let r = stock(&g, json!({"paths": [a], "location": "documents"})).expect("add");
    assert_eq!(r["added"][0]["device_path"], "/sdcard/Documents/letter-2.docx", "{r}");
    assert_eq!(r["added"][0]["mime"], "application/vnd.openxmlformats-officedocument.wordprocessingml.document");
    assert_eq!(g.files.borrow().get("/sdcard/Documents/Letter.docx").map(Vec::as_slice), Some(&b"theirs"[..]));
}

#[test]
fn native_and_stock_read_back_the_same_files() {
    let f = Files::new("parity");
    let p = json!({"paths": [f.put("a.pdf", PDF), f.put("b.txt", TXT)]});
    let (gs, gn) = (Guest { sdk: 34, ..Guest::default() }, Guest { sdk: 34, ..Guest::default() });
    let s = stock(&gs, p.clone()).expect("stock");
    let (n, asked) = native(&gn, p);
    let n = n.expect("native");
    assert_eq!(read_back(&n), read_back(&s));
    assert_eq!(read_back(&n).len(), 2);
    assert!(read_back(&n).iter().all(|(_, _, indexed)| *indexed));
    let diffs = sim_core::backend::parity_diff(&n, &s, crate::backend::parity_ignored("add_files"));
    assert!(diffs.is_empty(), "{diffs:?}");
    // Native asked the agent, not the shell's `content`.
    assert!(!gn.ran.borrow().iter().any(|l| l.starts_with("content ")), "{:?}", gn.ran.borrow());
    assert!(asked.iter().any(|r| r["action"] == "call" && r["method"] == "scan_file" && r["arg"] == "/sdcard/Download/a.pdf"), "{asked:?}");
    assert!(asked.iter().any(|r| r["action"] == "query" && r["where"] == "_data = '/storage/emulated/0/Download/b.txt'"), "{asked:?}");
    assert!(n["commands"].as_array().expect("commands").iter().any(|c| c.as_str().is_some_and(|c| c.starts_with("IContentProvider.call"))));
}

#[test]
fn a_refused_agent_scan_leaves_the_file_to_the_index_on_close() {
    let f = Files::new("refused");
    let g = Guest { sdk: 34, fuse: true, call_refused: true, ..Guest::default() };
    let (r, _) = native(&g, json!({"paths": [f.put("a.pdf", PDF)]}));
    let r = r.expect("add");
    assert_eq!(r["added"][0]["scan"], Value::Null, "{r}");
    assert_eq!(r["added"][0]["indexed"], true, "{r}");
}

#[test]
fn host_files_are_checked_before_the_device() {
    let f = Files::new("checks");
    let dir = f.0.display().to_string();
    let fake = f.put("fake.pdf", b"not a pdf at all");
    let photo = f.put("shot.jpg", &[0xFF, 0xD8, 0xFF, 0xE0]);
    let cases = [
        (json!({}), "missing `paths`"),
        (json!({"paths": []}), "`paths` is empty"),
        (json!({"paths": [1]}), "isn't a string"),
        (json!({"paths": ["relative.pdf"]}), "isn't an absolute path"),
        (json!({"paths": [format!("{dir}/nope.pdf")]}), "nope.pdf"),
        (json!({"paths": [dir]}), "isn't a file"),
        (json!({"paths": [fake]}), "named as a PDF, but its bytes are text"),
        (json!({"paths": [photo]}), "add_media"),
        (json!({"paths": (0..=docs::MAX_FILES).map(|_| "/x.pdf").collect::<Vec<_>>()}), "at most 100"),
    ];
    for (p, want) in cases {
        let err = host_documents(&p).expect_err(&p.to_string());
        assert!(err.contains(want), "{p}: {err}");
    }
    assert!(location(&json!({"location": "desktop"})).expect_err("bad").contains("`downloads` or `documents`"));
}

/// A device data directory with the Files app's app group container and one other.
fn ios_data(tag: &str) -> (sim_core::scratch::Scratch, PathBuf) {
    use crate::prefs::plist::{Plist, encode};
    let data = sim_core::scratch::Scratch::new(&format!("sa-files-ios-{tag}"));
    for (uuid, id) in [("11111111-AAAA", "group.com.apple.other"), ("22222222-BBBB", docs::IOS_LOCAL_STORAGE_GROUP)] {
        let dir = data.join("Containers/Shared/AppGroup").join(uuid);
        std::fs::create_dir_all(dir.join(docs::IOS_STORAGE_DIR)).expect("group dir");
        let meta = encode(&Plist::Dict(vec![("MCMMetadataIdentifier".into(), Plist::String(id.into()))])).expect("plist");
        std::fs::write(dir.join(crate::containers::METADATA), meta).expect("metadata");
    }
    let storage = data.join("Containers/Shared/AppGroup/22222222-BBBB").join(docs::IOS_STORAGE_DIR);
    (data, storage)
}

#[test]
fn ios_copies_into_on_my_iphone_under_the_hosts_name() {
    let f = Files::new("ios");
    let (data, storage) = ios_data("copy");
    let a = f.put("Quarterly Report.pdf", PDF);
    let b = f.put("notes.txt", TXT);
    std::fs::write(storage.join("NOTES.txt"), b"theirs").expect("existing");
    let r = ios(data.path(), &json!({"paths": [a, b], "location": "documents"})).expect("add");
    let added = r["added"].as_array().expect("added");
    assert_eq!(added[0]["name"], "Quarterly Report.pdf");
    assert_eq!(added[1]["name"], "notes-2.txt", "a name differing only in case is taken: {r}");
    assert!(added.iter().all(|a| a["listed"] == true), "{r}");
    assert_eq!(std::fs::read(storage.join("Quarterly Report.pdf")).expect("copied"), PDF);
    assert_eq!(std::fs::read(storage.join("NOTES.txt")).expect("kept"), b"theirs");
    let uri = added[0]["uri"].as_str().expect("uri");
    // The host's separator is percent-encoded too (`%5C` on Windows, where no iOS device runs).
    assert!(uri.starts_with("file://") && uri.contains("File%20Provider%20Storage") && uri.ends_with("Quarterly%20Report.pdf"), "{uri}");
    assert_eq!(added[0]["mime"], "application/pdf");
    assert_eq!(r["location"], "documents");
}

#[test]
fn ios_downloads_is_on_my_iphones_downloads_folder() {
    let f = Files::new("ios-dl");
    let (data, storage) = ios_data("dl");
    let r = ios(data.path(), &json!({"paths": [f.put("a.pdf", PDF)]})).expect("add");
    assert_eq!(std::fs::read(storage.join("Downloads/a.pdf")).expect("copied"), PDF);
    assert!(r["note"].as_str().expect("note").contains("On My iPhone/Downloads"), "{r}");
}

#[test]
fn ios_takes_a_photo_a_video_and_any_other_file_when_asked() {
    let f = Files::new("ios-any");
    let (data, storage) = ios_data("any");
    let (jpg, mp4) = (&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10][..], &b"\0\0\0\x18ftypisom\0\0\x02\0"[..]);
    let paths = [f.put("cat.jpg", jpg), f.put("clip.mp4", mp4), f.put("plan.sketch", &[1, 2, 3])];
    let err = ios(data.path(), &json!({"paths": paths})).expect_err("documents only by default");
    assert!(err.contains("add_media"), "{err}");
    let r = ios(data.path(), &json!({"paths": paths, "any_type": true, "location": "documents"})).expect("add");
    let mimes: Vec<_> = r["added"].as_array().expect("added").iter().map(|a| (a["mime"].clone(), a["listed"].clone())).collect();
    let want = ["image/jpeg", "video/mp4", "application/octet-stream"].map(|m| (json!(m), json!(true)));
    assert_eq!(mimes, want, "{r}");
    assert_eq!(std::fs::read(storage.join("cat.jpg")).expect("copied"), jpg);
    // One whose bytes aren't what its name says is refused before any is copied.
    let bad = json!({"paths": [f.put("new.jpg", jpg), f.put("fake.jpg", mp4)], "any_type": true, "location": "documents"});
    assert!(ios(data.path(), &bad).expect_err("not a photo").contains("fake.jpg"));
    assert!(!storage.join("new.jpg").exists());
}

#[test]
fn ios_without_the_files_storage_says_so_and_touches_nothing() {
    let f = Files::new("ios-none");
    let data = sim_core::scratch::Scratch::new("sa-files-ios-none");
    let err = ios(data.path(), &json!({"paths": [f.put("a.pdf", PDF)]})).expect_err("no group");
    assert!(err.contains(docs::IOS_LOCAL_STORAGE_GROUP), "{err}");
    // A bad file is named before the device's directory is looked at.
    let err = ios(data.path(), &json!({"paths": [f.put("b.pdf", TXT)]})).expect_err("bad file");
    assert!(err.contains("b.pdf"), "{err}");
}
