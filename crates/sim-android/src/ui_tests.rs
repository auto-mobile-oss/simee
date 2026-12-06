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
                    conn.write_all(&encode_frame(frame.as_bytes())).expect("write");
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
fn observe_returns_the_snapshot_and_skips_stray_frames() {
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
fn watch_starts_from_a_snapshot_and_applies_each_diff() {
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
    let now = watch.screen().snapshot();
    assert_eq!(now.windows[0].root.as_ref().expect("root").c[0].text.as_deref(), Some("On"));
    assert_eq!(watch.next(Duration::from_millis(50)).expect("quiet"), None, "nothing more changed");
    let mut client = watch.stop().expect("unwatch");
    client.release().expect("release");
}

#[test]
fn a_diff_for_another_frame_fails_the_watch() {
    let stale = DIFF.replace("\"base\":1", "\"base\":0");
    let stream = fake_server(move |op| if op == "watch" { vec![OBSERVE.into(), stale.clone()] } else { vec![] });
    let mut watch = UiClient::new(stream).expect("client").watch().expect("watch");
    let err = watch.next(Duration::from_secs(5)).expect_err("stale");
    assert!(err.contains("frame 0"), "{err}");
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
