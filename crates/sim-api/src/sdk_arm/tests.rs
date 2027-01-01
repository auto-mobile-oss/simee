//! Arming against the files fake adb: `run-as` writes into a device directory on the host, and
//! `adb reverse` keeps its table beside it. A fake SDK dials the reversed port as a device would.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::files::fake::{FakeFiles, Root, fake_files_adb};
use sim_android::testing::{FakeEmulator, fake_emulator, fake_stock_emulator};
use sim_android::{Android, Device};
use sim_core::scratch::Scratch;
use sim_ui::sdk_channel::ChannelFile;

use super::*;

const APP: &str = "com.example.app";
const OTHER: &str = "com.example.release";
const FILE: &str = "data/user/0/com.example.app/files/simee/sdk-channel.json";

struct Fixture {
    android: Android,
    fake: FakeFiles,
    _dir: Scratch,
    _emulator: FakeEmulator,
}

fn fixture(tag: &str, root: Root) -> Fixture {
    fixture_as(tag, root, false)
}

fn fixture_as(tag: &str, root: Root, stock: bool) -> Fixture {
    let dir = Scratch::short(&format!("sa-arm-{tag}"));
    let image = dir.join("sdk/system-images/android-34/google_apis/x86_64");
    std::fs::create_dir_all(&image).unwrap();
    std::fs::write(image.join("system.img"), b"s").unwrap();
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=google_apis\n").unwrap();
    let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
    android.running_dir = Some(dir.join("running"));
    android.create("phone", "system-images;android-34;google_apis;x86_64", None).unwrap();
    let fake = fake_files_adb(&android, root);
    let _emulator = if stock { fake_stock_emulator(&android, "phone") } else { fake_emulator(&android, "phone") };
    Fixture { android, fake, _dir: dir, _emulator }
}

impl Fixture {
    fn device(&self) -> Device {
        self.android.device("phone").unwrap()
    }

    /// `<avd>/simee/sdk.sock`, emu's native endpoint.
    fn sock(&self) -> std::path::PathBuf {
        emu_avd::sdk_socket(&self.device().avd.unwrap().dir)
    }

    fn serial(&self) -> String {
        self.device().running.unwrap().serial()
    }

    fn arm(&self, bundle: &str) -> Result<ChannelFile, String> {
        arm(&self.android, &self.device(), bundle, Allow::default())
    }

    fn disarm(&self, bundle: &str) -> Result<(), String> {
        disarm(&self.android, &self.device(), bundle, Allow::default())
    }

    /// The host port the device port is reversed to.
    fn host_port(&self, device_port: u16) -> u16 {
        let line = self.fake.reverses().into_iter().find(|l| l.contains(&format!(" tcp:{device_port} "))).unwrap();
        line.rsplit("tcp:").next().unwrap().parse().unwrap()
    }
}

fn golden(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../sim-ui/testdata/sdk").join(name);
    serde_json::from_str(std::fs::read_to_string(path).unwrap().trim_end()).unwrap()
}

/// What a device's SDK does with the file: dial the endpoint and say hello with the token.
fn hello(port: u16, bundle: &str, token: &str) -> Value {
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut hello = golden("msg-hello.jsonl");
    hello["token"] = json!(token);
    hello["bundle_id"] = json!(bundle);
    writeln!(&stream, "{hello}").unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// Nothing connects to `port` now that its bridge is gone. `disarm` joins the accept thread, which
/// drops the listener, before it returns: a refusal is owed at once. Two things outside it can still
/// accept for a moment: a child another test thread forked and has not exec-ed yet, which holds a copy
/// of the listener (so the connect is asked again for a few seconds), and another test's bridge that
/// was given the freed port (it is in `BRIDGES`, and this device's is not). A listener `disarm` left
/// open is neither, and fails.
fn assert_refused_once_closed(port: u16, what: &str) {
    let until = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            return;
        }
        if bridges().values().any(|b| b.host_port == port) {
            return;
        }
        assert!(std::time::Instant::now() < until, "{what}: port {port} still accepts and no live bridge owns it");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn sdk_arm_writes_the_channel_file_through_run_as_shaped_like_the_golden() {
    let f = fixture("file", Root::None);
    let file = f.arm(APP).unwrap();
    let text = std::fs::read_to_string(f.fake.on_device(FILE)).unwrap();
    assert_eq!(text, file.encode());
    let parsed = ChannelFile::parse(&text).unwrap();
    let golden = ChannelFile::parse(&std::fs::read_to_string("../../../sim-ui/testdata/sdk/channel-file.json").unwrap()).unwrap();
    assert_eq!((parsed.v, parsed.device.as_str()), (golden.v, f.serial().as_str()));
    assert_eq!(parsed.token.len(), golden.token.len());
    assert!(parsed.token.bytes().all(|b| b.is_ascii_hexdigit()));
    // emu's native endpoint first, then the reverse's: the golden's, on the first free port.
    let hosts: Vec<_> = parsed.endpoints.iter().map(|e| (e.host.as_str(), e.port)).collect();
    assert_eq!(hosts, [("10.0.2.2", 41000), ("127.0.0.1", 41001)]);
    assert_eq!(golden.endpoints[0], parsed.endpoints[0]);
    assert!(f.fake.calls().iter().any(|c| c.contains("run-as com.example.app")), "{:?}", f.fake.calls());
    disarm(&f.android, &f.device(), APP, Allow::default()).unwrap();
}

#[test]
fn sdk_arm_reverses_a_device_port_to_a_listener_a_fake_sdk_gets_welcome_from() {
    let f = fixture("welcome", Root::None);
    let file = f.arm(APP).unwrap();
    assert_eq!(f.fake.reverses().len(), 1);
    // The methods find the host by the id they resolve a device to: the AVD's name.
    assert_eq!(f.device().info.udid, "phone");
    assert!(SdkHost::of("phone").is_some());
    let host_port = f.host_port(41001);
    let welcome = hello(host_port, APP, &file.token);
    assert_eq!(welcome["t"], "welcome", "{welcome}");
    assert_eq!(welcome["device"], json!(f.serial()));
    // A token that isn't the app's is refused.
    assert_eq!(hello(host_port, APP, &"0".repeat(64))["t"], "refused");
    f.disarm(APP).unwrap();
}

#[test]
fn sdk_arm_disarm_removes_the_file_the_reverse_and_the_token() {
    let f = fixture("disarm", Root::None);
    let file = f.arm(APP).unwrap();
    let host_port = f.host_port(41001);
    f.disarm(APP).unwrap();
    assert!(!f.fake.on_device(FILE).exists());
    assert_eq!(f.fake.reverses(), Vec::<String>::new());
    assert_refused_once_closed(host_port, "the listener goes with the last app");
    // Disarming again is not an error: the file and the reverse are already gone.
    f.disarm(APP).unwrap();
    // The old token no longer works on the host's side.
    let host = SdkHost::of(&f.serial()).unwrap();
    assert!(host.events(APP, 0, 1).is_some());
    let again = f.arm(APP).unwrap();
    assert_ne!(again.token, file.token);
    f.disarm(APP).unwrap();
}

#[test]
fn sdk_arm_gives_a_second_app_its_own_token_and_port_on_the_one_listener() {
    let f = fixture("two", Root::None);
    f.fake.debuggable(OTHER);
    let (a, b) = (f.arm(APP).unwrap(), f.arm(OTHER).unwrap());
    assert_ne!(a.token, b.token);
    let ports: Vec<u16> = [&a, &b].iter().map(|c| c.endpoints.last().unwrap().port).collect();
    assert_eq!(ports, [41001, 41002]);
    assert_eq!(f.host_port(41001), f.host_port(41002), "one listener");
    let host_port = f.host_port(41001);
    assert_eq!(hello(host_port, APP, &a.token)["t"], "welcome");
    assert_eq!(hello(host_port, OTHER, &b.token)["t"], "welcome");
    // Arming an app again keeps its port and changes its token.
    let a2 = f.arm(APP).unwrap();
    assert_eq!(a2.endpoints, a.endpoints);
    assert_ne!(a2.token, a.token);
    assert_eq!(f.fake.reverses().len(), 2);
    // One app's disarm leaves the other's reverse and listener.
    f.disarm(APP).unwrap();
    assert_eq!(f.fake.reverses().len(), 1);
    assert_eq!(hello(host_port, OTHER, &b.token)["t"], "welcome");
    f.disarm(OTHER).unwrap();
    assert!(f.fake.reverses().is_empty());
}

#[test]
fn sdk_arm_skips_device_ports_simee_already_reversed() {
    let f = fixture("taken", Root::None);
    let android = &f.android;
    let d = f.device();
    crate::android_net::call(android, &d, "port_reverse", &json!({"action": "add", "device_port": 41001, "host_port": 9000})).unwrap();
    assert_eq!(f.arm(APP).unwrap().endpoints.last().unwrap().port, 41002);
    f.disarm(APP).unwrap();
    assert_eq!(f.fake.reverses().len(), 1, "a reverse simee didn't make for the channel stays");
}

#[test]
fn sdk_arm_refuses_a_non_debuggable_app_without_root_and_changes_nothing() {
    let f = fixture("release", Root::None);
    let err = f.arm(OTHER).unwrap_err();
    assert!(err.contains("isn't debuggable"), "{err}");
    assert!(f.fake.reverses().is_empty());
    assert!(!f.fake.on_device("data/user/0/com.example.release/files/simee/sdk-channel.json").exists());
    assert!(f.arm("../etc").unwrap_err().contains("package name"));
}

#[test]
fn sdk_arm_writes_a_release_app_as_root_where_the_image_gives_it() {
    let f = fixture("root", Root::Su);
    f.arm(OTHER).unwrap();
    assert!(f.fake.on_device("data/user/0/com.example.release/files/simee/sdk-channel.json").exists());
    f.disarm(OTHER).unwrap();
}

#[test]
fn sdk_arm_two_first_arms_at_once_share_one_host_and_both_apps_get_welcome() {
    let f = fixture("race", Root::None);
    f.fake.debuggable(OTHER);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| f.arm(APP).unwrap());
        let b = s.spawn(|| f.arm(OTHER).unwrap());
        (a.join().unwrap(), b.join().unwrap())
    });
    let ports: Vec<u16> = [&a, &b].iter().map(|c| c.endpoints.last().unwrap().port).collect();
    let host_port = f.host_port(ports[0]);
    assert_eq!(host_port, f.host_port(ports[1]));
    assert_eq!(hello(host_port, APP, &a.token)["t"], "welcome");
    assert_eq!(hello(host_port, OTHER, &b.token)["t"], "welcome");
    f.disarm(APP).unwrap();
    f.disarm(OTHER).unwrap();
}

/// What a device's SDK does with emu's native endpoint: dial the Unix socket and say hello.
fn hello_unix(path: &Path, bundle: &str, token: &str) -> Value {
    let stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut hello = golden("msg-hello.jsonl");
    hello["token"] = json!(token);
    hello["bundle_id"] = json!(bundle);
    writeln!(&stream, "{hello}").unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn sdk_arm_on_emu_serves_the_native_socket_until_the_last_disarm() {
    let f = fixture("native", Root::None);
    let file = f.arm(APP).unwrap();
    let sock = f.sock();
    assert_eq!(hello_unix(&sock, APP, &file.token)["t"], "welcome");
    f.fake.debuggable(OTHER);
    let other = f.arm(OTHER).unwrap();
    f.disarm(APP).unwrap();
    assert_eq!(hello_unix(&sock, OTHER, &other.token)["t"], "welcome", "an app is still armed");
    f.disarm(OTHER).unwrap();
    assert!(!sock.exists());
    assert!(std::os::unix::net::UnixStream::connect(&sock).is_err());
}

#[test]
fn sdk_arm_replaces_a_stale_native_socket_file() {
    let f = fixture("stale", Root::None);
    let sock = f.sock();
    // What a crashed simee leaves: a socket file nobody listens on.
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    crate::stale_socket::leave(&sock);
    assert!(sock.exists());
    let file = f.arm(APP).unwrap();
    assert_eq!(hello_unix(&sock, APP, &file.token)["t"], "welcome");
    f.disarm(APP).unwrap();
}

#[test]
fn sdk_arm_names_the_native_socket_another_process_serves() {
    let f = fixture("live", Root::None);
    let sock = f.sock();
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    let _other = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let err = f.arm(APP).unwrap_err();
    assert!(err.contains(&sock.display().to_string()), "{err}");
    assert!(f.fake.reverses().is_empty());
    assert!(sock.exists(), "the other process's socket stays");
}

#[test]
fn sdk_arm_on_a_stock_emulator_listens_on_no_unix_socket() {
    let f = fixture_as("stock", Root::None, true);
    let file = f.arm(APP).unwrap();
    assert!(!f.sock().exists());
    let hosts: Vec<_> = file.endpoints.iter().map(|e| (e.host.as_str(), e.port)).collect();
    assert_eq!(hosts, [("127.0.0.1", 41001)]);
    f.disarm(APP).unwrap();
}
