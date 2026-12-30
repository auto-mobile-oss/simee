use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use super::*;

/// A scratch directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("simee-mcp-daemon-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        Scratch(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("mcp.pid")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn record(pid: u32) -> Record {
    Record { pid, fields: json!({"addr": "127.0.0.1:8379", "version": "1.2.3"}) }
}

#[test]
fn pid_file_is_written_with_the_bound_address_and_mode_0600() {
    let dir = Scratch::new("write");
    let file = PidFile::write(&dir.file(), &record(4242), |_| false).expect("written");
    let text = std::fs::read_to_string(file.path()).expect("read");
    let v: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(v, json!({"pid": 4242, "addr": "127.0.0.1:8379", "version": "1.2.3"}));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(file.path()).expect("meta").permissions().mode() & 0o777, 0o600);
    }
    let names: Vec<_> = std::fs::read_dir(&dir.0).expect("dir").map(|e| e.expect("entry").file_name()).collect();
    assert_eq!(names, ["mcp.pid"], "the temporary name is gone");
}

#[test]
fn pid_file_of_an_api_server_says_what_identity_says() {
    let v = Record::of_socket(Path::new("/run/simee.sock")).to_json();
    let id = sim_api::identity();
    assert_eq!(
        v,
        json!({
            "pid": std::process::id(),
            "version": id["version"],
            "build": id["build"],
            "socket": "/run/simee.sock",
            "state_dir": id["state_dir"],
        })
    );
}

#[test]
fn pid_file_of_a_gone_process_is_replaced() {
    let dir = Scratch::new("stale");
    std::fs::write(dir.file(), r#"{"pid": 777}"#).expect("stale");
    let file = PidFile::write(&dir.file(), &record(4242), |pid| pid != 777).expect("replaced");
    assert_eq!(pid_in(&std::fs::read_to_string(file.path()).expect("read")), Some(4242));
}

#[test]
fn pid_file_that_is_not_a_record_is_replaced() {
    let dir = Scratch::new("garbage");
    std::fs::write(dir.file(), "not json").expect("garbage");
    PidFile::write(&dir.file(), &record(4242), |_| true).expect("replaced");
}

#[test]
fn pid_file_of_a_live_process_is_refused_and_left_alone() {
    let dir = Scratch::new("live");
    std::fs::write(dir.file(), r#"{"pid": 777}"#).expect("live");
    let e = PidFile::write(&dir.file(), &record(4242), |_| true).expect_err("refused");
    assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
    assert!(e.to_string().contains("777"), "{e}");
    assert_eq!(std::fs::read_to_string(dir.file()).expect("read"), r#"{"pid": 777}"#);
}

#[test]
fn pid_file_naming_this_process_is_rewritten_even_when_alive() {
    let dir = Scratch::new("self");
    std::fs::write(dir.file(), r#"{"pid": 4242}"#).expect("ours");
    PidFile::write(&dir.file(), &record(4242), |_| true).expect("rewritten");
}

#[test]
fn pid_file_is_removed_on_exit_but_not_when_another_daemon_replaced_it() {
    let dir = Scratch::new("remove");
    drop(PidFile::write(&dir.file(), &record(4242), |_| false).expect("written"));
    assert!(!dir.file().exists());

    let file = PidFile::write(&dir.file(), &record(4242), |_| false).expect("written");
    std::fs::write(dir.file(), r#"{"pid": 9}"#).expect("replaced by another");
    drop(file);
    assert!(dir.file().exists(), "another daemon's file stays");
}

#[test]
fn pid_file_registered_for_the_signal_drain_is_removed_by_it() {
    let dir = Scratch::new("registered");
    let file = PidFile::write(&dir.file(), &record(4242), |_| false).expect("written");
    register(&file);
    // Not `remove_registered`: it deletes every live session token's file, other tests' too where
    // they share a process, as under Bazel.
    remove_registered_pid_file();
    assert!(!dir.file().exists());
    drop(file);
}

#[cfg(unix)]
#[test]
fn pid_file_liveness_sees_this_process() {
    assert!(process_alive(std::process::id()).expect("alive"));
}

#[test]
fn orphan_watchdog_waits_for_the_launcher_to_be_gone_and_the_window_to_pass() {
    let t0 = Instant::now();
    let at = |s| t0 + Duration::from_secs(s);
    let mut dog = Watchdog::new(Duration::from_secs(10));
    // A live launcher never ends it, however long it takes.
    assert_eq!(dog.tick(at(0), true, 0, true), None);
    assert_eq!(dog.tick(at(1000), true, 0, true), None);
    // Gone: the window starts now.
    assert_eq!(dog.tick(at(1001), false, 0, true), None);
    assert_eq!(dog.tick(at(1010), false, 0, true), None);
    assert_eq!(dog.tick(at(1011), false, 0, true), Some(Reason::Orphaned));
}

#[test]
fn orphan_watchdog_restarts_the_window_when_a_session_is_open() {
    let t0 = Instant::now();
    let at = |s| t0 + Duration::from_secs(s);
    let mut dog = Watchdog::new(Duration::from_secs(10));
    assert_eq!(dog.tick(at(0), false, 0, true), None);
    assert_eq!(dog.tick(at(9), false, 1, true), None, "a session is open");
    assert_eq!(dog.tick(at(100), false, 1, true), None, "however long");
    assert_eq!(dog.tick(at(101), false, 0, true), None, "idle starts when the last one closes");
    assert_eq!(dog.tick(at(110), false, 0, true), None);
    assert_eq!(dog.tick(at(111), false, 0, true), Some(Reason::Orphaned));
}

#[test]
fn orphan_watchdog_restarts_the_window_when_the_launcher_comes_back() {
    let t0 = Instant::now();
    let at = |s| t0 + Duration::from_secs(s);
    let mut dog = Watchdog::new(Duration::from_secs(10));
    assert_eq!(dog.tick(at(0), false, 0, true), None);
    assert_eq!(dog.tick(at(9), true, 0, true), None, "a pid reused, or a wrong read");
    assert_eq!(dog.tick(at(12), false, 0, true), None);
}

#[test]
fn orphan_watchdog_ends_at_once_when_the_pid_file_is_removed() {
    let mut dog = Watchdog::new(Duration::from_secs(900));
    assert_eq!(dog.tick(Instant::now(), true, 3, false), Some(Reason::PidFileGone));
}

#[test]
fn orphan_watchdog_thread_ends_the_server_only_after_the_launcher_goes_and_sessions_close() {
    let launcher = Arc::new(AtomicBool::new(true));
    let sessions = Arc::new(AtomicUsize::new(1));
    let (tx, rx) = mpsc::channel();
    let watch = Watch {
        launcher_alive: Some(Box::new({
            let launcher = launcher.clone();
            move || launcher.load(Ordering::SeqCst)
        })),
        sessions: Box::new({
            let sessions = sessions.clone();
            move || sessions.load(Ordering::SeqCst)
        }),
        pid_file: None,
        idle: Duration::from_millis(60),
        poll: Duration::from_millis(5),
    };
    let handle = spawn(watch, move |reason| tx.send(reason).expect("send")).expect("spawn");
    let quiet = Duration::from_millis(200);
    assert!(rx.recv_timeout(quiet).is_err(), "launcher alive");
    launcher.store(false, Ordering::SeqCst);
    assert!(rx.recv_timeout(quiet).is_err(), "a session is open");
    sessions.store(0, Ordering::SeqCst);
    assert_eq!(rx.recv_timeout(Duration::from_secs(60)), Ok(Reason::Orphaned));
    handle.join().expect("the thread ends");
}

#[test]
fn orphan_watchdog_thread_ends_the_server_when_the_pid_file_goes() {
    let dir = Scratch::new("thread-file");
    let file = PidFile::write(&dir.file(), &record(std::process::id()), |_| false).expect("written");
    let (tx, rx) = mpsc::channel();
    let watch = Watch {
        launcher_alive: None,
        sessions: Box::new(|| 5),
        pid_file: Some(dir.file()),
        idle: Duration::from_secs(900),
        poll: Duration::from_millis(5),
    };
    let handle = spawn(watch, move |reason| tx.send(reason).expect("send")).expect("spawn");
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    file.remove();
    assert_eq!(rx.recv_timeout(Duration::from_secs(60)), Ok(Reason::PidFileGone));
    handle.join().expect("the thread ends");
}
