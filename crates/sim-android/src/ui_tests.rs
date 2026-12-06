use std::net::TcpListener;
use std::thread;

use sim_core::a11y::wire::encode_frame;

use super::*;

const OBSERVE: &str = r#"{"t":"observe","seq":1,"up":1000,"ms":4,"api":36,"displays":[{"id":0,"w":1080,"h":2400,"rot":0,"dpi":420}],
 "focus":{"input":null,"a11y":null},"ime":null,
 "windows":[{"id":5,"type":"application","layer":1,"b":[0,0,1080,2400],"active":true,"focused":true,"display":0,"pkg":"com.example","title":"Main",
   "root":{"k":"r","cls":"android.widget.FrameLayout","f":4608,"b":[0,0,1080,2400],"c":[{"k":"t","cls":"android.widget.TextView","text":"Off","f":4609,"b":[0,0,500,100]}]}}]}"#;

const DIFF: &str = r#"{"t":"diff","seq":2,"up":1300,"ms":3,"api":36,"displays":[{"id":0,"w":1080,"h":2400,"rot":0,"dpi":420}],
 "focus":{"input":null,"a11y":null},"ime":null,"base":1,"order":[5],"windows":[],"gone":[],
 "nodes":[{"w":5,"k":"t","cls":"android.widget.TextView","text":"On","f":4609,"b":[0,0,500,100],"ck":[]}],"drop":[]}"#;

/// A server on a local port that answers each request op with the frames `answer` gives.
fn fake_server(answer: impl Fn(&str) -> Vec<String> + Send + 'static) -> TcpStream {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut reader = FrameReader::new();
        let mut buf = [0u8; 4096];
        loop {
            while let Ok(Some(body)) = reader.next_frame() {
                // `{"op":"<op>"}`
                let text = String::from_utf8_lossy(&body).into_owned();
                for frame in answer(text.split('"').nth(3).unwrap_or_default()) {
                    if frame == "CLOSE" {
                        return;
                    }
                    conn.write_all(&encode_frame(frame.as_bytes()).expect("frame")).expect("write");
                }
            }
            match conn.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => reader.push(&buf[..n]),
            }
        }
    });
    TcpStream::connect(addr).expect("connect")
}

#[test]
fn observe_returns_the_observation_and_skips_stray_frames() {
    let stream = fake_server(|op| match op {
        "observe" => vec![r#"{"t":"pong","up":1}"#.into(), OBSERVE.into()],
        _ => vec![],
    });
    let mut client = UiClient::new(stream).expect("client");
    let snap = client.observe().expect("observe");
    assert_eq!(snap.head.seq, 1);
    assert_eq!(snap.windows[0].meta.pkg.as_deref(), Some("com.example"));
    assert_eq!(snap.windows[0].root.as_ref().expect("root").c[0].text.as_deref(), Some("Off"));
}

#[test]
fn a_refusal_is_the_servers_reason() {
    let stream = fake_server(|_| {
        vec![r#"{"t":"error","code":"busy","msg":"another UiAutomation client holds the device's accessibility connection"}"#.into()]
    });
    let err = UiClient::new(stream).expect("client").observe().expect_err("busy");
    assert!(err.contains("(busy)") && err.contains("another UiAutomation client"), "{err}");
}

#[test]
fn a_closed_connection_says_so() {
    let stream = fake_server(|_| vec!["CLOSE".into()]);
    let err = UiClient::new(stream).expect("client").observe().expect_err("closed");
    assert!(err.contains("closed the connection"), "{err}");
}

#[test]
fn watch_starts_from_an_observation_and_applies_each_diff() {
    let stream = fake_server(|op| match op {
        "watch" => vec![OBSERVE.into(), DIFF.into()],
        "unwatch" => vec![r#"{"t":"unwatched"}"#.into()],
        "release" => vec![r#"{"t":"released"}"#.into(), "CLOSE".into()],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    assert_eq!(watch.screen().seq(), 1);
    let diff = watch.next(Duration::from_secs(5)).expect("next").expect("a diff");
    assert_eq!((diff.base, diff.head.seq), (1, 2));
    let now = watch.screen().observation();
    assert_eq!(now.windows[0].root.as_ref().expect("root").c[0].text.as_deref(), Some("On"));
    assert_eq!(watch.next(Duration::from_millis(50)).expect("quiet"), None, "nothing more changed");
    let mut client = watch.stop().expect("unwatch");
    client.release().expect("release");
}

/// `frame` as a frame with sequence number `seq`, from `base` when it is a diff.
fn numbered(frame: &str, seq: u64, base: u64) -> String {
    frame
        .replace("\"seq\":1,", &format!("\"seq\":{seq},"))
        .replace("\"seq\":2,", &format!("\"seq\":{seq},"))
        .replace("\"base\":1", &format!("\"base\":{base}"))
}

/// The bug a second watcher caused (#2124's review): the server moved its base to a new frame
/// without telling the watchers it had, so the next diff named a frame this watch never saw. The
/// watch now sends `watch` again, skips diffs until the whole frame and carries on from there.
#[test]
fn a_watch_survives_a_diff_from_a_frame_it_never_saw() {
    let watches = std::sync::atomic::AtomicUsize::new(0);
    let stream = fake_server(move |op| match op {
        "watch" if watches.fetch_add(1, Ordering::SeqCst) == 0 => {
            // Watcher B joined on a still screen: the base moved to 2 silently, and a change makes 3.
            vec![OBSERVE.into(), numbered(DIFF, 3, 2), numbered(DIFF, 4, 3)]
        }
        // The resync: a diff already in flight, then the whole screen, then the next change.
        "watch" => vec![numbered(DIFF, 5, 4), numbered(&OBSERVE.replace("\"Off\"", "\"On\""), 5, 0), numbered(DIFF, 6, 5)],
        _ => vec![],
    });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let resynced = watch.next(Duration::from_secs(5)).expect("resync").expect("the whole frame, as a diff");
    assert_eq!((resynced.base, resynced.head.seq), (1, 5), "from the screen held to the server's");
    assert_eq!(resynced.nodes.len(), 1, "only the text changed: {resynced:?}");
    assert_eq!(watch.screen().seq(), 5);
    let next = watch.next(Duration::from_secs(5)).expect("next").expect("a diff");
    assert_eq!((next.base, next.head.seq), (5, 6));
}

#[test]
fn a_diff_that_misses_right_after_a_resync_fails_the_watch() {
    let stale = numbered(DIFF, 9, 8);
    let stream = fake_server(move |op| if op == "watch" { vec![OBSERVE.into(), stale.clone()] } else { vec![] });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let resynced = watch.next(Duration::from_secs(5)).expect("the first miss resyncs").expect("the whole frame");
    assert_eq!((resynced.base, resynced.head.seq), (1, 1), "the same screen again");
    let err = watch.next(Duration::from_secs(5)).expect_err("a second miss");
    assert!(err.contains("frame 8") && err.contains("right after a resync"), "{err}");
}

/// A client that fell behind gets the whole screen from the server on its own (its queued diffs
/// were dropped): the watch takes it as a diff from the screen it held.
#[test]
fn a_whole_frame_mid_watch_resets_the_screen() {
    let later = numbered(&OBSERVE.replace("\"Off\"", "\"On\""), 9, 0);
    let stream = fake_server(move |op| if op == "watch" { vec![OBSERVE.into(), later.clone(), numbered(DIFF, 10, 9)] } else { vec![] });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let reset = watch.next(Duration::from_secs(5)).expect("reset").expect("a diff");
    assert_eq!((reset.base, reset.head.seq), (1, 9));
    let now = watch.screen().observation();
    assert_eq!(now.windows[0].root.as_ref().expect("root").c[0].text.as_deref(), Some("On"));
    assert_eq!(watch.next(Duration::from_secs(5)).expect("next").expect("a diff").head.seq, 10);
}

#[test]
fn the_probe_reads_api_pid_liveness_and_the_pushed_dex() {
    let p = parse_probe("api 36\npid 4242 0123abcd\nalive\npushed\n");
    assert_eq!(p, Probe { api: 36, running: Some((4242, "0123abcd".into(), true)), pushed: true });
    let stale = parse_probe("api 34\npid 99 old\n");
    assert_eq!(stale.running, Some((99, "old".into(), false)), "a pid file whose process is gone or someone else");
    assert!(!stale.pushed);
    assert_eq!(parse_probe("api 29\n"), Probe { api: 29, running: None, pushed: false });
    let script = probe_script();
    assert!(script.contains(&dex_name()) && script.contains(PID_FILE) && script.contains("/proc/$p/cmdline"), "{script}");
}

#[test]
fn the_log_says_ready_or_why_not() {
    assert_eq!(parse_start(""), None);
    assert_eq!(parse_start("some ART warning\n"), None);
    assert_eq!(parse_start("simee-ui ready pid=812 api=36 version=abc\n"), Some(Ok((812, 36))));
    assert_eq!(
        parse_start("simee-ui error busy: another UiAutomation client holds it\n"),
        Some(Err("busy: another UiAutomation client holds it".into()))
    );
    assert!(matches!(parse_start("simee-ui ready pid=x\n"), Some(Err(e)) if e.contains("malformed")));
}

#[test]
fn holders_are_uiautomator_and_instrumentation() {
    let ps = "  PID ARGS\n  301 uiautomator\n  302 app_process /system/bin com.android.commands.am.Am instrument -w x/y\n  303 /system/bin/surfaceflinger\n  304 ps -A -o PID,ARGS\n";
    assert_eq!(holders(ps), ["301 uiautomator", "302 app_process /system/bin com.android.commands.am.Am instrument -w x/y"]);
}

#[test]
fn versions_sort_numerically() {
    let dir = std::env::temp_dir().join(format!("simee-ui-versions-{}", std::process::id()));
    for name in ["android-9", "android-36", "android-37.1", "android-30", "android-37.0"] {
        std::fs::create_dir_all(dir.join(name)).expect("mkdir");
    }
    let names: Vec<String> =
        by_version(&dir).iter().map(|p| p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned()).collect();
    assert_eq!(names, ["android-9", "android-30", "android-36", "android-37.0", "android-37.1"]);
    assert_eq!(platform_api(&dir.join("android-37.1")), Some(37));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_dex_is_named_for_its_source() {
    assert_eq!(dex_name(), format!("simee-ui-{}.dex", version()));
    assert_eq!(version().len(), 16);
    assert!(SOURCE.contains("public final class SimeeUi"), "the class is what app_process runs");
    assert!(SOURCE.contains(&format!("\"{}\"", wire::SOCKET)), "the server listens where the client forwards");
}

/// Builds the real server when this host has javac and an SDK (as a developer's Mac does); says
/// SKIP otherwise.
#[test]
fn the_server_builds_with_javac_and_d8() {
    let sdk = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Android/sdk")))
        .filter(|p| p.is_dir());
    let Ok(tools) = Toolchain::find(sdk.as_deref()) else {
        eprintln!("SKIP: no javac, d8 or android.jar on this host");
        return;
    };
    let dir = std::env::temp_dir().join(format!("simee-ui-build-{}", std::process::id()));
    let dex = build_cached(&dir, &tools).expect("build");
    let bytes = std::fs::read(&dex).expect("dex");
    assert!(bytes.starts_with(b"dex\n"), "a dex file");
    let left: Vec<String> = std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, [dex_name()], "no build directory is left");
    assert_eq!(dex_in(&dir, None).expect("cached"), dex, "a second call reuses it without a toolchain");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A device behind a fake adb, for `ui_start`: the n-th probe answers `probe.<n>` (or `probe`), a
/// start log reads as `log`, and every call is kept in `calls`.
#[cfg(unix)]
struct FakeDevice {
    dir: PathBuf,
    adb: Adb,
}

#[cfg(unix)]
impl FakeDevice {
    fn new(tag: &str) -> FakeDevice {
        let dir = std::env::temp_dir().join(format!("simee-ui-adb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let script = format!(
            r#"D='{dir}'
printf '%s\n' "$*" >> "$D/calls"
shift 2
case "$1" in
  shell)
    case "$2" in
      "echo api "*)
        n=$(( $(cat "$D/probes" 2>/dev/null || echo 0) + 1 )); echo $n > "$D/probes"
        if [ -f "$D/probe.$n" ]; then cat "$D/probe.$n"; else cat "$D/probe"; fi ;;
      "cat "*) cat "$D/log" 2>/dev/null ;;
    esac ;;
esac
exit 0
"#,
            dir = dir.display()
        );
        crate::testing::write_script(&dir.join("adb"), &script);
        let adb = Adb {
            adb: dir.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: crate::apps::Deadlines::default(),
        };
        FakeDevice { dir, adb }
    }

    fn set(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join(name), text).expect("write");
    }

    /// Each call's arguments after `-s <serial>`.
    fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default();
        text.lines().map(|l| l.trim_start_matches("-s emulator-5554 ").to_owned()).collect()
    }

    /// The start log each `app_process` call wrote to.
    fn start_logs(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter(|c| c.contains("app_process"))
            .filter_map(|c| c.split_once(" >").map(|(_, rest)| rest.split_whitespace().next().unwrap_or_default().to_owned()))
            .collect()
    }
}

#[cfg(unix)]
impl Drop for FakeDevice {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn no_build() -> Result<PathBuf, String> {
    Err("the device has the dex: no build".to_owned())
}

/// Two callers start at once: the loser's server can't take the socket and says `socket`. That
/// is the winner serving, not a failure: the loser waits for it and reuses it.
#[cfg(unix)]
#[test]
fn a_start_that_loses_the_socket_reuses_the_winner() {
    let d = FakeDevice::new("socket");
    d.set("probe.1", "api 36\npushed\n");
    d.set("probe", &format!("api 36\npid 812 {}\nalive\npushed\n", version()));
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken: another simee-ui server is running (Address in use)\n");
    assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 812, api: 36, reused: true }));
    let calls = d.calls();
    assert!(!calls.iter().any(|c| c.starts_with("push") || c.contains("simee-ui-*.dex")), "the dex is left alone: {calls:?}");
    let logs = d.start_logs();
    assert_eq!(logs.len(), 1, "{calls:?}");
    assert!(calls.contains(&format!("shell rm -f {}", logs[0])), "the losing start's log is removed: {calls:?}");
}

#[cfg(unix)]
#[test]
fn a_socket_held_by_another_version_says_so() {
    let d = FakeDevice::new("other-version");
    d.set("probe.1", "api 36\npushed\n");
    d.set("probe", "api 36\npid 812 0000000000000000\nalive\npushed\n");
    d.set("log", "simee-ui error socket: the abstract socket @simee-ui is taken\n");
    let err = d.adb.ui_start_with(&no_build).expect_err("another version");
    assert!(err.contains("another version (0000000000000000, pid 812)"), "{err}");
}

#[cfg(unix)]
#[test]
fn each_start_writes_its_own_log_and_the_server_s_becomes_the_log() {
    let d = FakeDevice::new("logs");
    d.set("probe", "api 36\npushed\n");
    d.set("log", "simee-ui ready pid=900 api=36 version=x\n");
    for _ in 0..2 {
        assert_eq!(d.adb.ui_start_with(&no_build), Ok(UiServer { pid: 900, api: 36, reused: false }));
    }
    let logs = d.start_logs();
    assert_eq!(logs.len(), 2);
    assert_ne!(logs[0], logs[1], "two starts never share a log");
    assert!(logs.iter().all(|l| l.starts_with("/data/local/tmp/simee-ui-start-") && l.ends_with(".log")), "{logs:?}");
    let calls = d.calls();
    assert!(calls.contains(&format!("shell mv -f {} {LOG}", logs[1])), "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains(&format!("rm -f {LOG}"))), "no start removes the running server's log: {calls:?}");
}

#[cfg(unix)]
#[test]
fn a_push_goes_to_a_temporary_name_and_spares_this_version() {
    let d = FakeDevice::new("push");
    d.set("probe", "api 36\n");
    d.set("log", "simee-ui ready pid=900 api=36 version=x\n");
    let local = d.dir.join("local.dex");
    let built = local.clone();
    assert!(d.adb.ui_start_with(&move || Ok(built.clone())).is_ok());
    let calls = d.calls();
    let push = calls.iter().find(|c| c.starts_with("push ")).expect("a push");
    let pushed = push.rsplit(' ').next().expect("target");
    assert!(pushed.starts_with(&format!("/data/local/tmp/.{}.", dex_name())), "{push}");
    assert!(calls.contains(&format!("shell {}", install_dex_script(pushed))), "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains("rm -f /data/local/tmp/simee-ui-*.dex")), "{calls:?}");
}

/// The install step on a real shell: the pushed file takes this version's name in one rename, and
/// only other versions' dexes go.
#[cfg(unix)]
#[test]
fn installing_the_dex_removes_only_other_versions() {
    let dir = std::env::temp_dir().join(format!("simee-ui-install-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let pushed = dir.join(format!(".{}.1", dex_name()));
    std::fs::write(&pushed, b"new").expect("pushed");
    std::fs::write(dir.join(dex_name()), b"loading").expect("current");
    std::fs::write(dir.join("simee-ui-0000000000000000.dex"), b"old").expect("old");
    std::fs::write(dir.join("simee-ui.log"), b"log").expect("log");
    let script = install_dex_script(&pushed.to_string_lossy()).replace(DEVICE_TMP, &dir.to_string_lossy());
    let ok = Command::new("/bin/sh").arg("-c").arg(&script).status().expect("sh").success();
    assert!(ok, "{script}");
    let mut left: Vec<String> =
        std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, [dex_name(), "simee-ui.log".to_owned()]);
    assert_eq!(std::fs::read(dir.join(dex_name())).expect("dex"), b"new");
    let _ = std::fs::remove_dir_all(&dir);
}
