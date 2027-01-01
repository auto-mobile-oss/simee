use std::time::Instant;

use super::*;

/// The columns of the library's two tables that the read-back uses.
const TABLES: &str = "CREATE TABLE ZASSET(Z_PK INTEGER PRIMARY KEY, ZUUID TEXT, ZWIDTH INTEGER); \
     CREATE TABLE ZADDITIONALASSETATTRIBUTES(Z_PK INTEGER PRIMARY KEY, ZASSET INTEGER, ZORIGINALFILENAME TEXT, ZORIGINALFILESIZE INTEGER);";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n and more";
const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2";
const THREW: &str = "add media failed: the simulator service threw an exception: Invalid domain=nil";

/// A device's data directory with a library, and host files beside it.
struct Device(sim_core::scratch::Scratch);

impl Device {
    fn new(tag: &str) -> Device {
        let d = Device(sim_core::scratch::Scratch::new(&format!("simee-photo-library-{tag}")));
        std::fs::create_dir_all(d.0.join("Media/PhotoData")).expect("dir");
        d.sql(TABLES);
        d.took("IMG_0001.JPG", 5, 640);
        d
    }
    fn sql(&self, sql: &str) {
        Connection::open(self.0.join("Media/PhotoData/Photos.sqlite")).expect("open").execute_batch(sql).expect("sql");
    }
    /// The library takes a file.
    fn took(&self, name: &str, bytes: usize, width: u32) {
        self.sql(&format!(
            "INSERT INTO ZASSET(ZUUID, ZWIDTH) VALUES('uuid-' || (SELECT count(*) + 1 FROM ZASSET), {width}); \
             INSERT INTO ZADDITIONALASSETATTRIBUTES(ZASSET, ZORIGINALFILENAME, ZORIGINALFILESIZE) \
             VALUES((SELECT max(Z_PK) FROM ZASSET), '{name}', {bytes});"
        ));
    }
    fn files(&self, files: &[(&str, &[u8])]) -> Vec<HostFile> {
        let paths: Vec<_> = files
            .iter()
            .map(|(name, bytes)| {
                std::fs::write(self.0.join(name), bytes).expect("file");
                self.0.join(name)
            })
            .collect();
        crate::android_media::host_files(&json!({"paths": paths}), sim_core::platform::Platform::Ios, None).expect("files")
    }
    fn library(&self) -> Library {
        Library::at(&self.0.join(""))
    }
}

/// A clock that moves only when a wait sleeps, calling `on` with how long it has slept.
struct Slept<F: FnMut(Duration)>(Instant, Duration, F);

impl<F: FnMut(Duration)> Clock for Slept<F> {
    fn now(&self) -> Instant {
        self.0 + self.1
    }
    fn sleep(&mut self, d: Duration) {
        self.1 += d;
        (self.2)(self.1);
    }
}

fn still() -> Slept<impl FnMut(Duration)> {
    Slept(Instant::now(), Duration::ZERO, |_| {})
}

#[test]
fn each_file_is_answered_with_its_own_asset() {
    let d = Device::new("own");
    // The library has the same picture from before, and the call names it twice: one new asset.
    d.took("a.png", PNG.len(), 64);
    let files = d.files(&[("a.png", PNG), ("clip.mp4", MP4)]);
    let twice = [files[0].path.clone(), files[1].path.clone(), files[0].path.clone()];
    let files = crate::android_media::host_files(&json!({"paths": twice}), sim_core::platform::Platform::Ios, None).expect("files");
    let library = d.library();
    for (name, bytes) in [("a.png", PNG.len()), ("clip.mp4", MP4.len())] {
        d.took(name, bytes, 64);
    }
    let mut clock = still();
    let got = confirm(&mut clock, &files, Ok(()), || library.gained()).expect("answer");
    let ids: Vec<_> = got["added"].as_array().expect("added").iter().map(|a| a["asset_id"].as_str().expect("id")).collect();
    assert_eq!(ids, ["uuid-3/L0/001", "uuid-4/L0/001", "uuid-3/L0/001"], "{got}");
    assert!(got["added"].as_array().expect("added").iter().all(|a| a["indexed"] == true && a.get("reason").is_none()), "{got}");
    assert_eq!(clock.1, Duration::ZERO, "listed at once: no wait");
}

#[test]
fn a_file_the_device_refused_is_named_and_the_others_are_added() {
    let d = Device::new("refused");
    let files = d.files(&[("a.png", PNG), ("vp9.mp4", MP4)]);
    let library = d.library();
    d.took("a.png", PNG.len(), 64);
    let mut clock = still();
    let got = confirm(&mut clock, &files, Err(THREW.into()), || library.gained()).expect("answer");
    assert_eq!((&got["added"][0]["indexed"], &got["added"][1]["indexed"]), (&json!(true), &json!(false)), "{got}");
    assert_eq!(got["added"][1]["asset_id"], Value::Null);
    assert!(got["added"][1]["reason"].as_str().is_some_and(|r| r.contains("codec") && r.contains(THREW)), "{got}");
    assert!(got["note"].as_str().is_some_and(|n| n.starts_with("1 of 2 files")), "{got}");
    assert_eq!(clock.1, LISTED_AFTER_FAILURE);
}

#[test]
fn a_call_that_added_nothing_is_an_error() {
    let d = Device::new("nothing");
    let files = d.files(&[("vp9.mp4", MP4)]);
    let library = d.library();
    let e = confirm(&mut still(), &files, Err(THREW.into()), || library.gained()).expect_err("refused");
    assert!(e.contains(THREW) && e.contains("No file was added") && e.contains("codec"), "{e}");
}

#[test]
fn a_slow_import_is_waited_for_until_the_limit() {
    let d = Device::new("slow");
    let files = d.files(&[("a.png", PNG)]);
    let library = d.library();
    let mut clock = Slept(Instant::now(), Duration::ZERO, |slept| {
        if slept == Duration::from_secs(3) {
            d.took("a.png", PNG.len(), 64);
        }
    });
    let got = confirm(&mut clock, &files, Ok(()), || library.gained()).expect("answer");
    assert_eq!((&got["added"][0]["indexed"], clock.1), (&json!(true), Duration::from_secs(3)), "{got}");

    let library = d.library();
    let mut clock = still();
    let got = confirm(&mut clock, &files, Ok(()), || library.gained()).expect("answer");
    assert_eq!((&got["added"][0]["indexed"], clock.1), (&json!(false), LISTED), "{got}");
    assert!(got["added"][0]["reason"].as_str().is_some_and(|r| r.contains("within 10 s")), "{got}");
}

#[test]
fn a_library_that_cant_be_read_is_said_not_guessed() {
    let d = Device::new("unread");
    let files = d.files(&[("a.png", PNG)]);
    d.sql("DROP TABLE ZASSET;");
    let library = d.library();
    let mut clock = still();
    let got = confirm(&mut clock, &files, Ok(()), || library.gained()).expect("answer");
    assert_eq!((&got["added"][0]["indexed"], clock.1), (&Value::Null, Duration::ZERO), "{got}");
    assert!(got["added"][0]["reason"].as_str().is_some_and(|r| r.contains("can't be read") && r.contains("ZASSET")), "{got}");
    let e = confirm(&mut clock, &files, Err(THREW.into()), || library.gained()).expect_err("failed");
    assert!(e.contains(THREW) && !e.contains("No file was added"), "{e}");
}

#[test]
fn a_file_with_no_picture_in_it_is_listed_with_a_warning() {
    let d = Device::new("blank");
    let files = d.files(&[("a.png", PNG)]);
    let library = d.library();
    d.took("a.png", PNG.len(), 0);
    let got = confirm(&mut still(), &files, Ok(()), || library.gained()).expect("answer");
    assert_eq!(got["added"][0]["indexed"], true);
    assert!(got["added"][0]["warning"].as_str().is_some_and(|w| w.contains("blank")), "{got}");
}

/// The same name in another Unicode form is found by its size; a name goes first.
#[test]
fn a_name_in_another_unicode_form_is_found_by_its_size() {
    let asset = |uuid: &str, name: &str, bytes| Asset { uuid: uuid.into(), name: name.into(), bytes, pictured: true };
    let files = [("\u{fc}.png".to_owned(), 7), ("b.png".to_owned(), 7), ("c.png".to_owned(), 9)];
    let found = matched(&files, vec![asset("b", "b.png", 7), asset("u", "u\u{308}.png", 7), asset("other", "c.png", 8)]);
    let ids: Vec<_> = found.iter().map(|a| a.as_ref().map(|a| a.uuid.as_str())).collect();
    assert_eq!(ids, [Some("u"), Some("b"), None]);
}

#[test]
fn simctls_failure_is_its_reason_not_its_stack() {
    assert_eq!(simctl_said(true, "noise"), Ok(()));
    let threw =
        "2026 simctl[1:2] stuff\n*** Terminating app due to uncaught exception 'X', reason: 'Y'\n*** First throw call stack:\n(\n 0 a\n)";
    assert_eq!(simctl_said(false, threw), Err("simctl addmedia: *** Terminating app due to uncaught exception 'X', reason: 'Y'".into()));
    assert_eq!(simctl_said(false, " Invalid device \n"), Err("simctl addmedia: Invalid device".into()));
}
