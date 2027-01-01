//! `simee host-app` end to end (#4487): simee's own Playground app started on host ART, 18 steps through its screens.
//! Skipped unless `SIMEE_E2E_HOST_APP` names its APK (`ondevice/android`'s playground, debug build). A fixture app built
//! here (`crates/emu-hostart/app/fixture`) shows what its broadcasts came to. Needs what
//! `host_app` needs (docs/host-app.md): the runtime and layoutlib installed, a system image, a C compiler.
//!
//! ```text
//! SIMEE_E2E_HOST_APP=/path/to/playground-app-debug.apk cargo nextest run -p simee --test e2e_host_app --run-ignored all
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// Each step and a text its screen has to show.
const STEPS: [(&str, &str); 18] = [
    ("tap Skip", "Continue as Guest"),
    ("tap Continue as Guest", "Settings"),
    ("tap Settings", "you@somewhere.net"),
    ("tap you@somewhere.net", ""),
    ("back", ""),
    ("tap Demos", "Open UX Flow"),
    ("tap Open UX Flow", ""),
    ("back", ""),
    ("back", ""),
    ("tap Discover", "TAP SCREEN"),
    ("swipe 540,1900,540,500,1500", ""),
    ("swipe 540,1900,540,600,1500", ""),
    ("swipe 540,1900,540,1250,1500", "Long press for options"),
    ("hold Long press for options", "Share"),
    ("tap Share", ""),
    ("tap Text", "Basic Text Field"),
    ("tap Basic Text Field", ""),
    ("text hello", "hello"),
];

/// The answer of `simee host-app`, with whether it exited 0. The app runs confined, as it does for anyone; on a Linux
/// kernel that can't confine a process it runs as this user and says so, unless `SIMEE_REQUIRE_SANDBOX` is set
/// (the CI job that runs it sets it), which makes that a failure. Running unconfined is fine here only because the APK
/// is simee's own Playground; an app of someone else's is never run with `--no-sandbox` by a test.
fn host_app(args: &[&str]) -> (bool, Value) {
    host_app_in(args, None)
}

/// [`host_app`] with its recordings kept in `recordings`.
fn host_app_in(args: &[&str], recordings: Option<&Path>) -> (bool, Value) {
    let run = |unconfined: bool| {
        let mut simee = Command::new(env!("CARGO_BIN_EXE_simee"));
        simee.arg("host-app").args(args).arg("--json");
        if let Some(dir) = recordings {
            simee.env("SIMEE_PERF_DIR", dir);
        }
        if unconfined {
            simee.args(["--no-sandbox", "--no-network"]);
        }
        simee.output().expect("simee runs")
    };
    let mut out = run(false);
    let refused = String::from_utf8_lossy(&out.stderr).contains("it can't be confined");
    if refused && std::env::var_os("SIMEE_REQUIRE_SANDBOX").is_none() {
        eprintln!("NOT CONFINED: this kernel can't confine the app, so it runs as you: {}", String::from_utf8_lossy(&out.stderr).trim());
        out = run(true);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}\n{}", String::from_utf8_lossy(&out.stderr)));
    if std::env::var_os("SIMEE_REQUIRE_SANDBOX").is_some() {
        assert_eq!(v["sandboxed"], true, "the app ran unconfined, where it must be confined: {v:#}");
    }
    (out.status.success(), v)
}

/// `apk` without its native libraries: where they don't load, `--strict` refuses an APK for them.
fn without_libraries(apk: &str, to: &Path) {
    let mut from = zip::ZipArchive::new(std::fs::File::open(apk).expect("the APK")).expect("a zip");
    let mut out = zip::ZipWriter::new(std::fs::File::create(to).expect("a copy"));
    for i in 0..from.len() {
        let entry = from.by_index_raw(i).expect("an entry");
        if !entry.name().expect("a name").starts_with("lib/") {
            out.raw_copy_file(entry).expect("copied");
        }
    }
    out.finish().expect("written");
}

#[test]
#[ignore = "needs host ART, a system image and the Playground's APK in SIMEE_E2E_HOST_APP"]
fn the_playgrounds_screens_are_walked() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app");
    let png = dir.join("last.png");
    let shot = format!("screenshot {}", png.display());
    let mut args = vec![apk.as_str()];
    for (step, _) in STEPS {
        args.extend(["--step", step]);
    }
    args.extend(["--step", &shot, "--step", "observe"]);
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    assert_eq!((v["status"].as_str(), v["package"].as_str()), (Some("done"), Some("dev.jasonpearson.automobile.playground")));
    for (i, (step, want)) in STEPS.iter().enumerate() {
        let texts = v["steps"][i]["texts"].as_array().expect("texts");
        assert!(want.is_empty() || texts.iter().any(|t| t.as_str() == Some(want)), "after `{step}`, {want:?} isn't in {texts:?}");
    }
    // On Linux `host_app` above says what it did where the kernel can't confine, and CI's `SIMEE_REQUIRE_SANDBOX` makes that a failure.
    if cfg!(target_os = "macos") {
        assert_eq!(v["sandboxed"], true);
    }
    let listed = v["stood_in"].as_array().expect("stand-ins").iter().any(|s| s["kind"] == "library");
    assert!(
        !listed,
        "its libraries load on a Mac (arm64-v8a) and on Linux (x86_64), where Android 14 and newer never ask for them: {:#}",
        v["stood_in"]
    );
    let picture = std::fs::read(&png).expect("the picture");
    assert!(picture.starts_with(b"\x89PNG") && picture.len() > 20_000, "a drawn screen: {} bytes", picture.len());
    assert!(!v["steps"][19]["elements"].as_array().expect("elements").is_empty());
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/emu-hostart/app/fixture")
}

/// The fixture that broadcasts to itself, packed with the SDK's `aapt2`; none without one.
fn broadcasts(to: &Path) -> Option<()> {
    let library = fixture().join("../../../emu-elfload/src/tests/libfixture.so");
    pack(
        &fixture().join("AndroidManifest.xml"),
        &[
            ("classes.dex", fixture().join("Broadcasts.dex")),
            ("lib/arm64-v8a/libfixture.so", library),
            ("lib/arm64-v8a/libdrawing.so", fixture().join("libdrawing.so")),
            ("lib/arm64-v8a/libopengl.so", fixture().join("libopengl.so")),
            // The NativeActivity's libraries for the other host, which load where the arm64 ones don't.
            ("lib/x86_64/libdrawing.so", fixture().join("libdrawing.x86_64.so")),
            ("lib/x86_64/libopengl.so", fixture().join("libopengl.x86_64.so")),
        ],
        to,
    )
}

/// Whether the tests of an app's own OpenGL run here, and the arguments that go with them. They run in the sandbox, as every
/// test of this file does, wherever simee's Android renderer is installed (`emu -provision-renderer`; the sandbox may read the
/// system libraries ANGLE links, docs/host-app.md "OpenGL ES"), and say "not run:" without it. The CI job that runs this file
/// installs the renderer (scripts/ci/host-app.sh), so there they run, confined.
fn opengl_runs() -> Option<&'static [&'static str]> {
    if cfg!(target_os = "macos") {
        return Some(&[]);
    }
    let angle = sdk_root().is_some_and(|sdk| {
        ["simee/renderer/current/lib64", "emulator/lib64"].iter().any(|d| sdk.join(d).join("gles_angle/libEGL.so").is_file())
    });
    if !angle {
        eprintln!("not run: simee's Android renderer isn't installed (emu -provision-renderer)");
        return None;
    }
    Some(&[])
}

/// An APK of a manifest and files.
fn pack(manifest: &Path, files: &[(&str, PathBuf)], to: &Path) -> Option<()> {
    pack_with(manifest, None, files, to)
}

fn aapt2() -> Option<PathBuf> {
    let tools = std::fs::read_dir(sdk_root()?.join("build-tools")).ok()?;
    tools.flatten().map(|d| d.path().join("aapt2")).filter(|p| p.is_file()).max()
}

/// The same with a folder of resources.
fn pack_with(manifest: &Path, resources: Option<&Path>, files: &[(&str, PathBuf)], to: &Path) -> Option<()> {
    let sdk = sdk_root()?;
    let aapt2 = aapt2()?;
    let compiled = to.with_extension("res.zip");
    if let Some(dir) = resources {
        let out = Command::new(&aapt2).args(["compile", "--dir"]).arg(dir).arg("-o").arg(&compiled).output().expect("aapt2 runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let platform =
        std::fs::read_dir(sdk.join("platforms")).ok()?.flatten().map(|d| d.path().join("android.jar")).filter(|p| p.is_file()).max()?;
    let out = Command::new(aapt2)
        .arg("link")
        .arg("--manifest")
        .arg(manifest)
        .arg("-I")
        .arg(platform)
        .arg("-o")
        .arg(to)
        .args(resources.map(|_| &compiled))
        .output();
    let out = out.expect("aapt2 runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let apk = std::fs::OpenOptions::new().read(true).write(true).open(to).expect("the APK");
    let mut apk = zip::ZipWriter::new_append(apk).expect("a zip");
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, file) in files {
        apk.start_file(*name, stored).expect("an entry");
        std::io::copy(&mut std::fs::File::open(file).expect("the file"), &mut apk).expect("copied");
    }
    apk.finish().expect("written");
    Some(())
}

fn sdk_root() -> Option<PathBuf> {
    let named = sdk();
    let home = || {
        std::env::var_os("HOME").map(|h| Path::new(&h).join(if cfg!(target_os = "macos") { "Library/Android/sdk" } else { "Android/Sdk" }))
    };
    named.or_else(home).filter(|d| d.is_dir())
}

/// Order, results, aborts, permissions and sticky ones are as on a phone, and the sender whose answer another app might
/// have changed is on the list, unreviewed, as is the ringer mode that a phone would have answered with. Its own native
/// library answers where there is a loader.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn broadcasts_go_as_on_a_phone() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-broadcasts");
    let apk = dir.join("broadcasts.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let (passed, v) = host_app(&[apk.to_str().expect("a path"), "--step", "observe"]);
    assert!(passed, "{v:#}");
    let mut texts: Vec<&str> = v["steps"][0]["texts"].as_array().expect("texts").iter().filter_map(Value::as_str).collect();
    texts.sort_unstable();
    let want = [
        "ABORTED: 2 start high",
        "BATTERY: 100",
        "Broadcasts",
        "HELD: received",
        if cfg!(target_os = "macos") { "LIBRARY: 42" } else { "LIBRARY: not loaded" },
        "NOBODY: 1 start",
        "ORDERED: 4 start high named low",
        "RINGER: null",
        "STICKY: kept",
        "STICKY: null once removed",
        "STICKY: received kept, sticky true",
    ];
    assert_eq!(texts, want, "{v:#}");
    let lists = [&v["stood_in"], &v["steps"][0]["stood_in"]];
    let mut of: Vec<(&str, bool)> = lists
        .iter()
        .filter_map(|l| l.as_array())
        .flatten()
        .filter_map(|s| Some((s["name"].as_str()?.strip_prefix("a broadcast ")?, s["harmless"].is_string())))
        .collect();
    of.sort_unstable();
    let want = [
        ("nothing here answers: simee.fixture.NOBODY", false),
        ("nothing here receives: simee.fixture.EARLY", true),
        ("nothing here receives: simee.fixture.GUARDED", true),
        ("nothing here receives: simee.fixture.LACKED", true),
        ("nothing here receives: simee.fixture.STICKY", true),
        ("the system keeps: android.media.RINGER_MODE_CHANGED", false),
    ];
    assert_eq!(of, want, "{v:#}");
}

/// Nothing a start needs is left to a stand-in nobody has read: strict lets it through.
#[test]
#[ignore = "needs host ART, a system image and the Playground's APK in SIMEE_E2E_HOST_APP"]
fn a_start_is_exact() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-strict");
    let mut plain = dir.join("plain.apk");
    if cfg!(target_os = "macos") {
        plain = apk.into();
    } else {
        without_libraries(&apk, &plain);
    }
    let (passed, v) = host_app(&[plain.to_str().expect("a path"), "--strict"]);
    assert!(passed, "{v:#}");
    assert_eq!((v["status"].as_str(), v["exact"].as_bool()), (Some("done"), Some(true)));
    // The runtime opened its code, so the next start won't have all of it checked again.
    let copies = sdk().expect("ANDROID_HOME names the SDK the run used").join("simee/host-art/host-app/apks");
    let mut names = std::fs::read_dir(&copies).expect("the copies").flatten().map(|f| f.path());
    assert!(names.any(|p| p.extension().is_some_and(|e| e == "dm")), "no note in {}", copies.display());
}

/// A boot image made on this machine serves each later start. More than one start: what the runtime does once an app's start
/// is over runs beside the app, and art-16.0.0_r4-3's first build ended some runs there.
#[test]
#[ignore = "needs host ART, a system image and simee's Playground APK"]
fn a_boot_image_serves_every_start() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let (passed, v) = host_app(&[&apk, "--install"]);
    assert!(passed && v["boot_image"] == true, "{v:#}");
    for _ in 0..6 {
        let (passed, v) = host_app(&[&apk, "--step", "observe"]);
        assert!(passed && v["boot_image"] == true, "{v:#}");
    }
}

/// The SDK the tests' runs use.
fn sdk() -> Option<PathBuf> {
    ["ANDROID_HOME", "ANDROID_SDK_ROOT"].iter().find_map(std::env::var_os).map(PathBuf::from)
}

/// What another thread is still making is waited for, and a spinner that never stops isn't. The thread also collects
/// garbage, which the app outlives.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_screen_is_looked_at_once_it_has_loaded() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-loading");
    let apk = dir.join("loading.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let args = [apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Loading", "--step", "observe"];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let texts = v["steps"][0]["texts"].as_array().expect("texts");
    assert!(texts.iter().any(|t| t == "LOADED"), "{v:#}");
    // Loading takes under 1 s and the spinner gets 1.5 s; work on another thread would get 10 s.
    assert!(v["start_ms"].as_u64().expect("a time") < 8_000, "{v:#}");
}

/// A media session finds its service through a module of the framework, which only a started process has set up. An
/// accessibility service is on, without which Flutter tells no texts.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_media_session_opens() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-playing");
    let apk = dir.join("playing.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let args = [apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Playing", "--step", "observe"];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let texts = v["steps"][0]["texts"].as_array().expect("texts");
    assert!(texts.iter().any(|t| t == "SESSION: true [Phone true], accessible true"), "{v:#}");
}

/// Video in each format this build decodes, into buffers and on a surface: what the fixture says is what it says on an
/// Android 16 emulator.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn an_app_decodes_video() {
    let Some(_) = sdk() else { return };
    let dir = sim_core::scratch::Scratch::new("e2e-host-app-video");
    let (apk, png) = (dir.join("fixture.apk"), dir.join("video.png"));
    if broadcasts(&apk).is_none() {
        return;
    }
    let picture = format!("screenshot {}", png.display());
    // The screen says all of it once the last is decoded, which a swipe on nothing gives time for.
    let args = [
        apk.to_str().expect("a path"),
        "--activity",
        "simee.fixture.broadcasts.Showing",
        "--step",
        "swipe 900,2000 900,1990 1500",
        "--step",
        "observe",
        "--step",
        &picture,
    ];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let texts = v["steps"][1]["texts"].to_string();
    let formats = [
        ("video/avc", cfg!(feature = "openh264")),
        ("video/x-vnd.on2.vp8", cfg!(feature = "vp8")),
        ("video/x-vnd.on2.vp9", cfg!(feature = "vp9")),
        ("video/av01", cfg!(feature = "av1")),
    ];
    for (format, here) in formats {
        let said = if here { "64x64, red at 0, blue at 500, stopped: IllegalStateException; shown 2" } else { "no decoder" };
        assert!(texts.contains(&format!("{format}: {said}")), "{format}: {texts}");
    }
    if formats.iter().any(|(_, here)| *here) {
        assert!(shows(&png, (200, 500), [0, 0, 255]), "the last picture is blue");
    }
}

/// Web servers over TLS on 127.0.0.1 that answer each request with "hello", with certificates of an authority made for
/// this run, which nobody else trusts: the good one, and for each fault of a certificate one that has it. The tests have no TLS of their own: aws-lc's C would come with it.
struct Tls {
    server: std::process::Child,
    port: u16,
    /// Of the servers whose certificate is expired, self-signed, for another name, and of another key than is pinned.
    faulty: Vec<u16>,
    /// The authority's certificate.
    authority: PathBuf,
    /// The SHA-256 of the good server's public key, as a pin-set names it.
    pin: String,
}

impl Drop for Tls {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

const HELLO: &str = "
import socket, ssl, sys, threading
def context(cert, key):
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)
    return tls
def serve(server, tls):
    while True:
        try:
            with tls.wrap_socket(server.accept()[0], server_side=True) as c:
                f = c.makefile('rwb')
                while f.readline().strip():
                    pass
                f.write(b'HTTP/1.1 200 OK\\r\\nContent-Length: 5\\r\\nConnection: close\\r\\n\\r\\nhello')
                f.flush()
        except OSError:
            pass
good, old = context('server.pem', 'server.key'), context('old.pem', 'server.key')
good.sni_callback = lambda c, name, _: setattr(c, 'context', old) if str(name).startswith('expired.') else None
all = [good] + [context(*pair.split(':')) for pair in sys.argv[1:]]
servers = [socket.create_server(('127.0.0.1', 0)) for _ in all]
for server, tls in zip(servers[1:], all[1:]):
    threading.Thread(target=serve, args=(server, tls), daemon=True).start()
print(*(s.getsockname()[1] for s in servers), flush=True)
serve(servers[0], good)
";

impl Tls {
    fn start(dir: &Path) -> Tls {
        use std::io::{BufRead as _, BufReader};
        let openssl = |args: &str| {
            let out = Command::new("openssl").current_dir(dir).args(args.split(' ')).output().expect("openssl runs");
            assert!(out.status.success(), "openssl {args}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let names = "subjectAltName=DNS:localhost,DNS:expired.simee.invalid,DNS:api.simee.invalid,IP:127.0.0.1\n";
        std::fs::write(dir.join("names"), names).expect("written");
        std::fs::write(dir.join("elsewhere"), "subjectAltName=DNS:elsewhere.simee.invalid\n").expect("written");
        openssl("req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 2 -subj /CN=simee-fixture");
        openssl("req -newkey rsa:2048 -nodes -keyout server.key -out server.csr -subj /CN=localhost");
        openssl("req -newkey rsa:2048 -nodes -keyout other.key -out other.csr -subj /CN=localhost");
        let signed = |csr: &str, names: &str, out: &str| {
            openssl(&format!("x509 -req -in {csr} -CA ca.pem -CAkey ca.key -CAcreateserial -days 2 -extfile {names} -out {out}"));
        };
        signed("server.csr", "names", "server.pem");
        signed("server.csr", "elsewhere", "elsewhere.pem");
        signed("other.csr", "names", "other.pem");
        openssl(
            "req -x509 -newkey rsa:2048 -nodes -keyout self.key -out self.pem -days 2 -subj /CN=localhost -addext subjectAltName=DNS:localhost",
        );
        // The same, two days of 2020: `ca` is what every openssl takes dates from.
        let ca = "[ca]\ndefault_ca=a\n[a]\ndatabase=index\nnew_certs_dir=.\nrand_serial=yes\ndefault_md=sha256\npolicy=p\nunique_subject=no\n[p]\ncommonName=supplied\n";
        std::fs::write(dir.join("ca.cnf"), ca).expect("written");
        std::fs::write(dir.join("index"), "").expect("written");
        openssl(
            "ca -config ca.cnf -batch -notext -cert ca.pem -keyfile ca.key -startdate 200101000000Z -enddate 200103000000Z -extfile names -in server.csr -out old.pem",
        );
        openssl("x509 -in server.pem -pubkey -noout -out public.pem");
        openssl("pkey -pubin -in public.pem -outform der -out public.der");
        openssl("dgst -sha256 -binary -out public.sha public.der");
        let pin = openssl("base64 -in public.sha");
        let mut python = Command::new("python3");
        python.args(["-I", "-c", HELLO, "old.pem:server.key", "self.pem:self.key", "elsewhere.pem:server.key", "other.pem:other.key"]);
        let mut server = python.current_dir(dir).stdout(std::process::Stdio::piped()).spawn().expect("python3 runs");
        let mut line = String::new();
        let said = BufReader::new(server.stdout.take().expect("piped")).read_line(&mut line);
        let mut tls = Tls { server, port: 0, faulty: Vec::new(), authority: dir.join("ca.pem"), pin };
        said.expect("its ports");
        let mut ports = line.split_whitespace().map(|p| p.parse().expect("a port"));
        tls.port = ports.next().expect("a port");
        tls.faulty = ports.collect();
        tls
    }
}

/// A server on 127.0.0.1 that sends each line and datagram back with "got " before it. What begins as TLS does goes to `tls`.
fn echo(tls: u16) -> u16 {
    use std::io::{BufRead as _, BufReader, Write as _};
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = tcp.local_addr().expect("bound").port();
    let udp = std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the same port");
    std::thread::spawn(move || {
        let mut b = [0; 64];
        while let Ok((n, from)) = udp.recv_from(&mut b) {
            let _ = udp.send_to(&[b"got ", &b[..n]].concat(), from);
        }
    });
    std::thread::spawn(move || {
        for one in tcp.incoming().flatten() {
            std::thread::spawn(move || {
                let mut first = [0];
                if one.peek(&mut first).is_ok_and(|n| n == 1) && first == [0x16] {
                    let to = std::net::TcpStream::connect(("127.0.0.1", tls)).expect("the TLS server");
                    let (from, back) = (one.try_clone().expect("cloned"), to.try_clone().expect("cloned"));
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut &from, &mut &back);
                        let _ = back.shutdown(std::net::Shutdown::Write);
                    });
                    let _ = std::io::copy(&mut &to, &mut &one);
                    let _ = one.shutdown(std::net::Shutdown::Both);
                    return;
                }
                let mut line = String::new();
                if BufReader::new(&one).read_line(&mut line).is_ok() && !line.is_empty() {
                    let _ = (&one).write_all(format!("got {line}").as_bytes());
                }
            });
        }
    });
    port
}

/// A name server on this host that knows one name, at 10.1.2.3, and says of every other that there is none.
fn name_server(name: &str) -> String {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("a port");
    let at = socket.local_addr().expect("bound").to_string();
    let wire: Vec<u8> = name.split('.').flat_map(|l| [&[l.len() as u8][..], l.as_bytes()].concat()).chain([0]).collect();
    std::thread::spawn(move || {
        let mut q = [0; 512];
        while let Ok((n, from)) = socket.recv_from(&mut q) {
            if n < 12 + 4 {
                continue;
            }
            let mut a = q[..n].to_vec();
            let known = q[12..n - 4] == wire[..];
            a[2..4].copy_from_slice(&[0x81, if known { 0x80 } else { 0x83 }]);
            if known && q[n - 3] == 1 {
                a[7] = 1;
                a.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 1, 2, 3]);
            }
            let _ = socket.send_to(&a, from);
        }
    });
    at
}

/// What the fixture says of a phone on Wi-Fi, as an Android 16 emulator does, but for its datagram, which `adb reverse` brings no server.
const ONLINE: &[&str] = &[
    "active true",
    "all true",
    "can wifi internet true, validated true, unmetered true, no vpn true, unrestricted true, trusted true, foreground true, awake true",
    "link interface wlan0, addresses true, default route true, servers true, proxy null, private false",
    "info WIFI, connected true, available true, state CONNECTED/CONNECTED, roaming false, extra",
    "info of wifi true",
    "metered false",
    "default active true",
    "restricted background 1",
    "proxy null",
    "wifi 3 true",
    "wifi network <unknown ssid> 02:00:00:00:00:00 COMPLETED, address true, speed true",
    "flight mode 0",
    "default callback available, capabilities, link, blocked false",
    "callback available, capabilities, link, blocked false",
    "requested available, capabilities, link, blocked false",
    "cellular",
    "pending network true, request true",
    "pending listen network true, request true",
    "changed 1 gone false",
    "wifi changed 3",
    "tcp got tcp, no delay true, keep alive false, to true 127.0.0.1",
    "tcp of the network got tcp, no delay true, keep alive false, to true 127.0.0.1",
    "udp got udp from true, bound true",
    "refused ConnectException: failed to connect to /127.0.0.1 (port N)",
    "refused at once ConnectException: failed to connect to /127.0.0.1 (port N)",
    "refused errno 111, is ECONNREFUSED true",
    "option keep alive false, then true, numbers 1 9",
    "too late SocketTimeoutException: Read timed out",
    "no such name UnknownHostException: Unable to resolve host \"nobody.invalid\"",
    "bound true true true null",
    "localhost true",
    "of the network true",
    "http IOException: Cleartext HTTP traffic to 127.0.0.1 not permitted",
    "https 200 hello",
    "https of an old certificate UnknownHostException",
    "https of another name UnknownHostException",
    "https of nobody trusted SSLHandshakeException: java.security.cert.CertPathValidatorException: Trust anchor for certification path not found.",
    "named UnknownHostException: Unable to resolve host \"api.simee.invalid\"",
    "tcp by name UnknownHostException",
    "resolver ",
    "asked UnknownHostException",
    "resolver asked ",
    "library tcp got tcp; udp got udp; refused errno 111; localhost 0; named 7; no such name 7; certificates many 1, reads 1; of conscrypt many 1, reads 1",
    "okhttp 200 hello",
    "okhttp named UnknownHostException",
    "okhttp http UnknownServiceException: CLEARTEXT communication to 127.0.0.1 not permitted",
    "trusts many true, all of them the system's true, the same true",
    "tls expired SSLHandshakeException",
    "tls self-signed SSLHandshakeException",
    "tls wrong name SSLPeerUnverifiedException",
    "tls unpinned SSLHandshakeException",
];

/// The fixture that says what the phone tells of its network (Online.kt), with rules for the app's network: for localhost
/// and names under simee.invalid, and for no other, it trusts the authority of `tls` and pins the good server's key. The
/// APK names the echo server's port `at` and those of the faulty servers, and `public`, a server on the network, when a
/// test asks one.
fn online_apk(dir: &Path, tls: &Tls, at: u16, public: Option<&str>, apk: &Path) {
    let res = dir.join("res");
    std::fs::create_dir_all(res.join("raw")).expect("a folder");
    std::fs::create_dir_all(res.join("xml")).expect("a folder");
    std::fs::copy(&tls.authority, res.join("raw/authority.pem")).expect("copied");
    let rules = format!(
        r#"<network-security-config><domain-config><domain>localhost</domain><domain includeSubdomains="true">simee.invalid</domain><pin-set><pin digest="SHA-256">{}</pin></pin-set><trust-anchors><certificates src="@raw/authority" /></trust-anchors></domain-config></network-security-config>"#,
        tls.pin
    );
    std::fs::write(res.join("xml/network.xml"), rules).expect("written");
    let manifest = std::fs::read_to_string(fixture().join("AndroidManifest.xml")).expect("the manifest");
    let ruled = manifest.replace("<application ", "<application android:networkSecurityConfig=\"@xml/network\" ");
    assert_ne!(ruled, manifest);
    std::fs::write(dir.join("AndroidManifest.xml"), ruled).expect("written");
    std::fs::write(dir.join("port"), at.to_string()).expect("written");
    let faulty: Vec<String> = tls.faulty.iter().map(u16::to_string).collect();
    std::fs::write(dir.join("tls"), faulty.join(" ")).expect("written");
    let mut files = vec![
        ("classes.dex", fixture().join("Broadcasts.dex")),
        ("assets/port", dir.join("port")),
        ("assets/tls", dir.join("tls")),
        ("lib/arm64-v8a/libnetwork.so", fixture().join("libnetwork.so")),
        ("lib/x86_64/libnetwork.so", fixture().join("libnetwork.x86_64.so")),
    ];
    if let Some(public) = public {
        std::fs::write(dir.join("public"), public).expect("written");
        files.push(("assets/public", dir.join("public")));
    }
    pack_with(&dir.join("AndroidManifest.xml"), Some(&res), &files, apk).expect("an APK");
}

/// The lines the fixture's screen has after its `ONLINE:`.
fn online_said(texts: &str) -> Vec<String> {
    texts.lines().skip(1).map(|l| l.trim().to_owned()).collect()
}

/// `host_app` on the fixture's screen, without the sandbox: types the port, taps Go and reads what it says. The answer and
/// the screen's text.
fn online_run(apk: &Path, at: u16, network: &[&str]) -> (Value, String) {
    let mut simee = Command::new(env!("CARGO_BIN_EXE_simee"));
    simee.arg("host-app").arg(apk).args(["--activity", "simee.fixture.broadcasts.Online", "--json", "--no-sandbox"]).args(network);
    simee.args(["--step", "tap port", "--step", &format!("text {at}"), "--step", "tap Go"]);
    // Time for what waits for a server that doesn't answer, and for callbacks that don't come.
    for _ in 0..3 {
        simee.args(["--step", "swipe 900,2300 900,2290 2500"]);
    }
    let out = simee.args(["--step", "observe"]).output().expect("simee runs");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    assert!(out.status.success(), "{v:#}");
    let texts = v["steps"].as_array().and_then(|s| s.last()).map(|s| s["texts"].clone()).unwrap_or_default();
    let said =
        texts.as_array().into_iter().flatten().filter_map(Value::as_str).find(|t| t.starts_with("ONLINE")).unwrap_or_default().to_owned();
    (v, said)
}

/// Runs an app without the sandbox on purpose, as the tests of the network below do: simee's own fixture, with a server on this host. It asks for one name, which
/// is nobody's.
#[test]
#[ignore = "needs host ART, a system image and the SDK's build tools"]
fn without_the_sandbox_the_phone_is_on_wifi() {
    let Some(_) = sdk() else { return };
    let dir = sim_core::scratch::Scratch::new("e2e-host-app-online");
    let apk = dir.join("fixture.apk");
    if aapt2().is_none() {
        return eprintln!("skipped: no aapt2 in the SDK");
    }
    let tls = Tls::start(&dir);
    let at = echo(tls.port);
    online_apk(&dir, &tls, at, None, &apk);
    let run = |network: &[&str]| online_run(&apk, at, network);
    let (v, said) = run(&[]);
    assert_eq!((&v["sandboxed"], &v["network"]), (&json!(false), &json!(true)));
    let lines = online_said(&said);
    assert_eq!(lines.len(), ONLINE.len(), "{said}");
    for (line, want) in lines.iter().zip(ONLINE) {
        assert!(
            line.starts_with(want)
                && (!(want.starts_with("refused") && want.contains("ConnectException"))
                    || line.ends_with("ECONNREFUSED (Connection refused)")),
            "{line}\n{want}"
        );
    }
    let outside = v.to_string();
    assert!(!outside.contains("the network: "), "using it is nothing that stands in: {v:#}");
    // The run's own names: one listed, and one that only its own server knows.
    let dns = json!({"hosts": {"api.simee.invalid": "127.0.0.1", "expired.simee.invalid": "127.0.0.1", "wrong.simee.invalid": "127.0.0.1"}, "servers": [name_server("other.simee.invalid")]}).to_string();
    let (v, said) = run(&["--dns", &dns]);
    for line in [
        "named api.simee.invalid 127.0.0.1",
        "tcp by name got tcp",
        "resolver rcode 0 127.0.0.1",
        "asked 10.1.2.3",
        "resolver asked rcode 0 10.1.2.3",
        "named 0; no such name 7",
        "https of an old certificate SSLHandshakeException: Chain validation failed",
        "https of another name SSLPeerUnverifiedException",
        "okhttp named 200 hello",
    ] {
        assert!(said.contains(line), "{line}: {said}\n{v:#}");
    }
    // Using the network is nothing that stands in: a sign-in to a server of this host is an exact run, strictly.
    let out = Command::new(env!("CARGO_BIN_EXE_simee"))
        .arg("host-app")
        .arg(&apk)
        .args([
            "--activity",
            "simee.fixture.broadcasts.Online",
            "--json",
            "--no-sandbox",
            "--strict",
            "--step",
            "tap Sign in",
            "--step",
            "observe",
        ])
        .output()
        .expect("simee runs");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    assert!(out.status.success(), "{v:#}");
    assert_eq!(v["exact"], true, "{v:#}");
    assert!(v.to_string().contains("Signed in: got sign in"), "{v:#}");
    let (v, said) = run(&["--no-network"]);
    assert_eq!(v["network"], false);
    assert!(said.contains("active false") && said.contains("metered true") && !said.contains("got tcp"), "flight mode: {said}");
}

/// The fixture says the same of its phone, its sockets and its certificates on host ART as on an emulator on Wi-Fi, each
/// run here. The emulator reaches the servers of this computer by `adb reverse`, and its datagrams go to 10.0.2.2.
/// SIMEE_E2E_HOST_APP_EMULATOR is the serial of an emulator that is running; the test turns its Wi-Fi on, installs the
/// fixture and removes it.
#[test]
#[ignore = "needs what the other host_app tests do, and an emulator named in SIMEE_E2E_HOST_APP_EMULATOR"]
fn the_phone_on_wifi_is_what_an_emulator_says() {
    let Some(serial) = std::env::var("SIMEE_E2E_HOST_APP_EMULATOR").ok().filter(|s| !s.is_empty()) else {
        return eprintln!("not run: SIMEE_E2E_HOST_APP_EMULATOR names no emulator");
    };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-online-emulator");
    let tls = Tls::start(&dir);
    let at = echo(tls.port);
    let apk = dir.join("fixture.apk");
    online_apk(&dir, &tls, at, None, &apk);
    let (_, ours) = online_run(&apk, at, &[]);

    let adb = sdk_root().expect("an SDK").join("platform-tools/adb");
    let adb = |args: &[&str]| {
        let out = Command::new(&adb).args(["-s", &serial]).args(args).output().expect("adb runs");
        assert!(out.status.success(), "adb {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    adb(&["shell", "cmd connectivity airplane-mode disable; svc wifi enable; sleep 10"]);
    let ports: Vec<String> = std::iter::once(at).chain(tls.faulty.iter().copied()).map(|p| format!("tcp:{p}")).collect();
    for port in &ports {
        adb(&["reverse", port, port]);
    }
    // One a run that failed left is signed with that run's key, which no other replaces.
    adb(&["shell", "pm uninstall simee.fixture.broadcasts || true"]);
    adb(&["install", "-r", signed(&dir, &apk).to_str().expect("a path")]);
    adb(&["shell", "am", "force-stop", "simee.fixture.broadcasts"]);
    let (port, udp) = (at.to_string(), "10.0.2.2");
    adb(&["shell", "am", "start", "-W", "-n", "simee.fixture.broadcasts/.Online", "--es", "port", &port, "--es", "udp", udp]);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(90);
    let theirs = loop {
        adb(&["shell", "uiautomator", "dump", "/sdcard/simee-online.xml"]);
        let tree = adb(&["shell", "cat", "/sdcard/simee-online.xml"]);
        // The text is quoted with whichever mark it doesn't hold; its last line says the app is through.
        let said = ['"', '\''].into_iter().find_map(|q| tree.split(&format!("text={q}ONLINE:&#10;")).nth(1)?.split(q).next());
        if let Some(said) = said.filter(|s| s.contains("&#10;tls unpinned ")) {
            let said = said.replace("&#10;", "\n").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">");
            break format!("ONLINE:\n{}", said.replace("&apos;", "'").replace("&amp;", "&"));
        }
        assert!(std::time::Instant::now() < until, "the emulator said nothing: {tree}");
        std::thread::sleep(std::time::Duration::from_millis(500));
    };
    adb(&["shell", "rm", "/sdcard/simee-online.xml"]);
    adb(&["uninstall", "simee.fixture.broadcasts"]);
    for port in &ports {
        adb(&["reverse", "--remove", port]);
    }

    // Aside from what is the host's or its clock's: where a failed connection says it came from (Linux forgets the
    // address, a Mac keeps it) and the dates in what is said of an old certificate, each in its phone's time zone.
    let aside = |said: &str| -> Vec<String> {
        let cut = |line: String| match (line.find(" from /"), line.find("Certificate expired at ")) {
            (Some(from), _) => {
                let end = line[from..].find(" (port N)").map_or(line.len(), |n| from + n);
                format!("{}{}", &line[..from], &line[end..])
            }
            (_, Some(at)) => line[..at].to_owned(),
            _ => line,
        };
        online_said(said).into_iter().map(cut).collect()
    };
    let (ours, theirs) = (aside(&ours), aside(&theirs));
    println!("host_app: {ours:#?}\nthe emulator: {theirs:#?}");
    let differ: Vec<_> = ours.iter().zip(&theirs).filter(|(a, b)| a != b).collect();
    assert!(differ.is_empty() && ours.len() == theirs.len(), "host_app and the emulator differ: {differ:#?}");
}

/// A server with a certificate from a root the image trusts is answered. SIMEE_E2E_HOST_APP_PUBLIC is its `https` URL;
/// without it, as by default, nothing leaves this computer.
#[test]
#[ignore = "needs what the other host_app tests do, and the network: a server named in SIMEE_E2E_HOST_APP_PUBLIC"]
fn a_public_server_is_trusted() {
    let Some(public) = std::env::var("SIMEE_E2E_HOST_APP_PUBLIC").ok().filter(|s| !s.is_empty()) else {
        return eprintln!("not run: SIMEE_E2E_HOST_APP_PUBLIC names no server");
    };
    assert!(public.starts_with("https://"), "{public}");
    let Some(_) = sdk() else { return };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-public");
    let tls = Tls::start(&dir);
    let at = echo(tls.port);
    let apk = dir.join("fixture.apk");
    online_apk(&dir, &tls, at, Some(&public), &apk);
    let (v, said) = online_run(&apk, at, &[]);
    assert!(online_said(&said).iter().any(|l| l == "public 200"), "{said}\n{v:#}");
}

/// What the fixture's screen with sound says, as an Android 16 emulator does: of a decoder what comes out, and again after
/// the end and after a seek.
const DECODED: [(&str, bool, [&str; 4]); 2] = [
    (
        "mp4a-latm",
        cfg!(feature = "aac"),
        [
            "c2.android.aac.decoder 8 10 [8000, 510000]",
            "[audio/raw 44100 2 -1] [4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096]",
            "flushed  [4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096]",
            "sought  [4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096, 4096]",
        ],
    ),
    (
        "opus",
        cfg!(feature = "opus"),
        [
            "c2.android.opus.decoder 8 5 [6000, 510000]",
            "[audio/raw 48000 2 -1] [2592, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840]",
            "flushed  [2592, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840]",
            "sought  [2592, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840, 3840]",
        ],
    ),
];
/// When each sample comes, and how loud the tones of 440 and 1000 Hz are on either side.
const HEARD: &str = "[0, 20, 40, 60, 80, 100, 120, 140, 160, 180, 200, 220] [[0.4, 0.0], [0.0, 0.4]]";

/// Sound in each format this build decodes, and tracks that nobody hears and that keep a speaker's time.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn an_app_decodes_and_plays_sound() {
    let Some(_) = sdk() else { return };
    let dir = sim_core::scratch::Scratch::new("e2e-host-app-sound");
    let apk = dir.join("fixture.apk");
    if broadcasts(&apk).is_none() {
        return;
    }
    // The screen says all of it once the last track has played, which a swipe on nothing gives time for.
    let args = [
        apk.to_str().expect("a path"),
        "--activity",
        "simee.fixture.broadcasts.Sounding",
        "--step",
        "swipe 900,2000 900,1990 7000",
        "--step",
        "observe",
    ];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let said = v["steps"][1]["texts"][0].as_str().unwrap_or_default();
    let mut lines = said.lines().skip(1).map(str::trim);
    let mut next = || lines.next().unwrap_or_else(|| panic!("all of it: {said}"));
    for (format, here, says) in DECODED {
        if !here {
            assert!(next().contains("NoSuchElement"), "{format}: {said}");
            continue;
        }
        assert_eq!(next(), format!("{format} {}", says[0]));
        for s in &says[1..] {
            assert_eq!(next(), format!("{s} {HEARD}"));
        }
    }
    // How long writing took and where a track is depend on how busy the machine is, but it is never early.
    let ms = |line: &str, before: &str| -> u32 {
        line.split_once(before).and_then(|(_, l)| l.split(' ').next()?.parse().ok()).unwrap_or_else(|| panic!("{before}: {line}"))
    };
    assert_eq!(next(), "least 1296 3544 7072 7680 15376 mono 3840 float 15360 5.1 23040 wrong -2 native 48000");
    let stream = next();
    assert!(stream.starts_with("stream 1 1 48000 2 2 3 24000 24000 session true before 48000 0 0 a second "), "{stream}");
    assert!(ms(stream, "a second ") >= 900 && ms(stream, "twice as fast 2.0 ") >= 700, "{stream}");
    for s in [" ms 96000 at ", " time true true gaps ", " paused 2 true flushed 0 ran out ~24000 ", " stopped 1 0 "] {
        assert!(stream.contains(s), "{s}: {stream}");
    }
    assert!(stream.ends_with(" ms released 0 play() called on uninitialized AudioTrack."), "{stream}");
    assert_eq!(next(), "fixed 2 24000 1 loop 0 at ~24000 3 again 0 0 -2");
    assert_eq!(next(), "marks 0 0 true true");
    assert_eq!(next(), "focus 1 1 15 48000 960");
}

/// What the fixture's screen with a WebView says, as an Android 16 emulator without a network does.
const BROWSED: &[&str] = &[
    "package: com.google.android.webview 133.0.6943.137 694313732",
    "feature: true",
    "roles: [ASSISTANT, BROWSER, CALL_REDIRECTION, CALL_SCREENING, DIALER, EMERGENCY, HOME, SMS, WALLET]",
    "held: []",
    "getJavaScriptEnabled: false",
    "getTextZoom: 100",
    "new: null  100 false 0 0",
    "error: https://simee.invalid/page true GET -2 net::ERR_NAME_NOT_RESOLVED",
    "title: Webpage not available",
    "visible: https://simee.invalid/page",
    "started: about:blank null about:blank about:blank",
    "error: file:///android_asset/none.html true GET -1 net::ERR_FILE_NOT_FOUND",
    "list: 3 2 file:///android_asset/none.html true",
    "cookies: true true one=1; two=2 null",
    "datagram: true true ::/:: IOException sendto failed: ENETUNREACH (Network is unreachable) SocketTimeoutException",
    "over",
];

/// A WebView shows no page here, and the screen around it is the app's.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_web_view_is_empty() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-browsing");
    let apk = dir.join("browsing.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    // The screen does one thing after the other for 7 seconds, which the drag waits for.
    let args = [apk, "--activity", "simee.fixture.broadcasts.Browsing", "--step", "swipe 500,1500 500,1490 7500", "--step", "observe"];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let said = v["steps"][1]["texts"][0].as_str().unwrap_or_default();
    let missing: Vec<&&str> = BROWSED.iter().filter(|b| !said.lines().any(|l| l == **b)).collect();
    assert!(missing.is_empty(), "missing {missing:#?} in {said}");
    assert!(v["stood_in"].to_string().contains("WebView: an empty one"), "{v:#}");

    // Without the native library, which alone has a strict run refused where simee doesn't load one.
    let plain = dir.join("plain.apk");
    pack(&fixture().join("AndroidManifest.xml"), &[("classes.dex", fixture().join("Broadcasts.dex"))], &plain).expect("packed before");
    let plain = plain.to_str().expect("a path");
    let (passed, v) = host_app(&[plain, "--activity", "simee.fixture.broadcasts.Browsing", "--strict"]);
    assert!(!passed && v["status"] == "refused", "{v:#}");
}

/// What the fixture's screen is told of the surface it draws in, as on an Android 16 emulator.
const DREW: &[&str] = &[
    "image: true 30x20 false [255, 0, 0, 255]",
    "images: [0, 255, 0, 255] null",
    "created: true Rect(0, 0 - 1080, 300)",
    "changed: 4 1080x300",
    "filled: 1080x300 false",
    "redraw",
    "changed: 4 1080x200",
    "destroyed: true",
    "texture: 1080x300 true",
    "texture filled: 1080x300 false",
    "bitmap: 1080x300 ff0000ff",
];

/// Whether the pixel at `x`, `y` of the PNG is `color`.
fn shows(png: &Path, (x, y): (usize, usize), color: [u8; 3]) -> bool {
    let picture = sim_core::frame::decode_png(&std::fs::read(png).expect("a picture")).expect("a PNG");
    let at = (y * picture.width as usize + x) * 4;
    picture.rgba[at..at + 3] == color
}

/// A screen that draws by itself: in a SurfaceView, a TextureView and an ImageReader, and as an activity in a library that has the window to itself.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn an_app_draws_in_its_own_surfaces() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-drawing");
    let apk = dir.join("drawing.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    let shot = dir.join("shot.png");
    let screenshot = format!("screenshot {}", shot.display());
    let args = [
        apk,
        "--activity",
        "simee.fixture.broadcasts.Drawing",
        "--step",
        "swipe 500,1500 500,1490 3000",
        "--step",
        "observe",
        "--step",
        &screenshot,
    ];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let said = v["steps"][1]["texts"].to_string();
    let missing: Vec<&&str> = DREW.iter().filter(|b| !said.contains(**b)).collect();
    assert!(missing.is_empty(), "missing {missing:#?} in {said}");
    assert!(shows(&shot, (540, 250), [255, 0, 0]), "the surface is red");
    assert!(shows(&shot, (540, 450), [0, 0, 255]), "the TextureView under it is blue");

    let args = [apk, "--activity", "android.app.NativeActivity", "--step", "tap 200,400", "--step", &screenshot];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let output = v["output"].as_str().unwrap_or_default();
    let mut lines = output.lines().filter_map(|l| l.split_once("simee.drawing: ")).map(|l| l.1);
    // `ANativeActivity.sdkVersion`, and the configuration's: the platform's SDK version, which is Android 16's (API 36) on both hosts.
    let api = 36;
    let create = format!("create: sdk {api} saved 0, the configuration's {api}, touch 3");
    for told in [
        create.as_str(),
        "start",
        "resume",
        "window: 1 1 format 4",
        "first: lock 0 1, 1080x2400 format 4, all 1",
        "first: posted 0 1",
        "geometry: 0",
        "then: 1 format 1",
        "small: lock 0 1, 300x200 format 1, all 1",
        "small: posted 0 1",
        "bad geometry: 1",
        "surface: 1 the same 1",
        "motion 0: 1 at 200,400 tool 1",
        "motion 1: 1 at 200,400 tool 1",
    ] {
        assert!(lines.any(|l| l == told), "{told}, in its order, in {output}");
    }
    assert!(shows(&shot, (540, 1200), [0, 0, 255]), "the window is blue");
}

/// Whether the pixel at `x`, `y` of the PNG is within a few levels of `color`: what a video may change.
fn nearly(png: &Path, (x, y): (usize, usize), color: [u8; 3]) -> bool {
    let picture = sim_core::frame::decode_png(&std::fs::read(png).expect("a picture")).expect("a PNG");
    let at = (y * picture.width as usize + x) * 4;
    picture.rgba[at..at + 3].iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 6)
}

/// A recorded run (#6477): each picture is copied once by a CPU on its way to the encoder, and comes out of the video in the
/// colors it went in.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_recorded_run_keeps_its_colors_and_copies_once() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-record");
    let apk = dir.join("drawing.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let args = [
        apk.to_str().expect("a path"),
        "--activity",
        "simee.fixture.broadcasts.Drawing",
        "--record",
        "--step",
        "swipe 500,1500 500,1490 3000",
        "--step",
        "observe",
    ];
    let (passed, v) = host_app_in(&args, Some(&dir));
    assert!(passed, "{v:#}");
    let drawn = v["frames"]["drawn"].as_u64().expect("a count");
    assert!(drawn > 0, "{v:#}");
    assert_eq!(v["frames"]["cpu_copies"], drawn, "one copy a frame: {v:#}");
    let id = v["recording"]["id"].as_str().unwrap_or_else(|| panic!("{v:#}"));
    let png = dir.join("frame.png");
    let out = Command::new(env!("CARGO_BIN_EXE_simee"))
        .args(["recording", "frame", id, "9000000000000000", "--out"])
        .arg(&png)
        .env("SIMEE_PERF_DIR", &*dir)
        .output()
        .expect("simee runs");
    let why = String::from_utf8_lossy(&out.stderr);
    if why.contains("unsupported") {
        return eprintln!("colors not looked at: {}", why.trim());
    }
    assert!(out.status.success(), "{why}");
    // The video is 576x1280 of a screen of 1080x2400.
    assert!(nearly(&png, (288, 133), [255, 0, 0]), "the surface is red");
    assert!(nearly(&png, (288, 240), [0, 0, 255]), "the TextureView under it is blue");
}

/// An app's own library, loaded by `System.loadLibrary` from the APK's `lib/x86_64`, does what JNI lets it: a string each way, an
/// exception it throws into Java, a C++ exception it catches itself, a thread-local variable, and a thread of its own that
/// attaches and calls Java with variable arguments. The answers are what a phone's give (JNI's specification, and C++'s and
/// `thread_local`'s: one count for each thread).
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn an_apps_own_library_loads_and_does_what_jni_lets_it() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-native");
    let apk = dir.join("native.apk");
    let library = fixture().join("../../../emu-elfload/src/tests/x86_64/libjnidemo.so");
    let files = [("classes.dex", fixture().join("Broadcasts.dex")), ("lib/x86_64/libjnidemo.so", library)];
    if pack(&fixture().join("AndroidManifest.xml"), &files, &apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    let (passed, v) = host_app(&[apk, "--activity", "simee.fixture.broadcasts.Native", "--step", "observe"]);
    assert!(passed, "{v:#}");
    let said = v["steps"][0]["texts"].to_string();
    for told in [
        "greet: hello, simee",
        "doubled: 42",
        "exception: caught negative from the library",
        "cpp: boom from C++",
        "counter: [1, 2] then [1]",
        "thread: from a thread 7 2.5",
    ] {
        assert!(said.contains(told), "{told} is not in {said}");
    }
    // Its library loaded, so it is not among those that stand in for what the host can't load.
    let listed = v["stood_in"].as_array().expect("stand-ins").iter().any(|s| s["kind"] == "library");
    assert!(!listed, "the library loaded: {:#}", v["stood_in"]);
}

/// With the phone's animations off, both an app's animator and the setting that Compose reads say so, and nothing waits.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn animations_are_at_their_end_at_once_when_they_are_off() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-moving");
    let apk = dir.join("moving.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    for (flag, said) in
        [(None, "setting 1.0, scale 1.0, ended in its time"), (Some("--no-animations"), "setting 0.0, scale 0.0, ended at once")]
    {
        let mut args = vec![apk, "--activity", "simee.fixture.broadcasts.Moving", "--step", "observe"];
        args.extend(flag);
        let (passed, v) = host_app(&args);
        assert!(passed, "{v:#}");
        assert_eq!(v["steps"][0]["texts"][0], said, "{v:#}");
    }
}

/// Errors, signals, options and flags have Android's numbers in the app's own code and work with them, as an emulator of
/// Android 16 answered each. A Mac's own are others; the first line stands for every constant's number.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn the_systems_numbers_are_androids() {
    let said = [
        "constants: -1938099584",
        "none there: 2 ENOENT",
        "a directory with a file: 39 ENOTEMPTY",
        "a long name: 36 ENAMETOOLONG",
        "a loop: 40 ELOOP",
        "a pipe: 11 EAGAIN, (1, 4), 3, not a socket: 88 ENOTSOCK",
        "a pair: 11 EAGAIN, 2, no such option: 92 ENOPROTOOPT, gone: 32 EPIPE",
        "locks: true, OverlappingFileLockException",
        "memory: true, 7, neither shared nor private: 22 EINVAL",
        "processes: answered kotlin.Unit, no such signal: 22 EINVAL",
        "the system: true, true, 100, 22 EINVAL",
        "java.nio: DirectoryNotEmptyException, NoSuchFileException, FileAlreadyExistsException, 2",
        "java.net: true, 5, true",
        "refused: ConnectException",
    ];
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-numbers");
    let apk = dir.join("numbers.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let (passed, v) = host_app(&[apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Numbers", "--step", "observe"]);
    assert!(passed, "{v:#}");
    let texts = v["steps"][0]["texts"][0].as_str().expect("a text");
    assert_eq!(texts.lines().collect::<Vec<_>>(), said, "{v:#}");
}

/// The screen turns for an activity that asks, as on an Android 16 emulator of the same size: one is made again, one that
/// handles it is told, another opens sideways by its manifest and gives its result to the one below.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn the_screen_turns_for_an_activity_that_asks() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-turning");
    let apk = dir.join("turning.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    for (name, sideways, upright) in
        [("Turning", "made 2, told 0", "made 3, told 0"), ("TurningItself", "made 1, told 1", "made 1, told 2")]
    {
        let activity = format!("simee.fixture.broadcasts.{name}");
        let steps = ["tap sideways", "tap other side", "tap upright", "tap open wide", "tap done"];
        let mut args = vec![apk, "--activity", &activity];
        args.extend(steps.iter().flat_map(|step| ["--step", *step]));
        let (passed, v) = host_app(&args);
        assert!(passed, "{v:#}");
        let wide = |by: &str, rotation: u8, asked: u8, bars: &str, last: &str| {
            format!(
                "{by}: landscape 914x411 smallest 411\napplication 914x411, window 2400x1080, view 2400x1080\n\
                 rotation {rotation}, asked for {asked}, bars {bars}\n{last}, result none"
            )
        };
        let high = format!(
            "{name}: portrait 411x914 smallest 411\napplication 411x914, window 1080x2400, view 1080x2400\n\
             rotation 0, asked for 1, bars 0,63,0,126\n{upright}, result none"
        );
        let want = [
            wide(name, 1, 6, "0,63,126,0", sideways),
            wide(name, 3, 8, "126,63,0,0", sideways),
            high,
            wide("Wide", 1, 0, "0,63,126,0", "made 1, told 0"),
        ];
        let said = |i: usize| {
            let texts = v["steps"][i]["texts"].as_array().expect("texts");
            texts.iter().filter_map(Value::as_str).find(|t| t.contains("rotation")).expect("what it found").to_owned()
        };
        for (i, want) in want.iter().enumerate() {
            assert_eq!(&said(i), want, "{} of {name}: {v:#}", steps[i]);
            let screen = if i == 2 { Value::Null } else { serde_json::json!({"width": 2400, "height": 1080}) };
            assert_eq!(v["steps"][i]["screen"], screen, "{} of {name}", steps[i]);
        }
        let back = said(4);
        assert!(back.contains("portrait 411x914") && back.ends_with(&format!("{upright}, result 7")), "{back}");
    }
}

/// Back in an app built for Android 16, as on its emulator: an `OnBackInvokedCallback` gets it, then the screen ends, and
/// `onBackPressed` is only for a screen whose manifest entry says so. Android 15 has it the other way round.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn back_goes_where_the_manifest_says() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-back");
    let apk = dir.join("back.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    let after = |activity: &str| {
        let (passed, v) =
            host_app(&[apk, "--activity", activity, "--step", "back", "--step", "observe", "--step", "back", "--step", "observe"]);
        assert!(passed, "{v:#}");
        let texts = [1, 3].map(|i| v["steps"][i]["texts"][0].as_str().expect("a text").to_owned());
        (texts, v["runtime"]["api"].as_u64().expect("the runtime's API level"))
    };
    let (texts, api) = after("simee.fixture.broadcasts.BackLast");
    let expected = if api >= 36 { ["Back: open\ninvoked", "last"] } else { ["Back: open\npressed", "Back: open\npressed\npressed"] };
    assert_eq!(texts, expected, "on API {api}");
    assert_eq!(after("simee.fixture.broadcasts.BackOn").0[0], "BackOn: open\ninvoked");
    assert_eq!(after("simee.fixture.broadcasts.BackOff").0, ["BackOff: open\npressed", "BackOff: open\npressed\npressed"]);
}

/// Java's own OpenGL: a `GLSurfaceView`, and `EGL14` with `GLES30` in a `TextureView`'s surface.
#[test]
#[ignore = "needs host ART, a system image, simee's Android renderer and the SDK's aapt2 and a platform"]
fn an_app_draws_with_javas_opengl() {
    let Some(more) = opengl_runs() else { return };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-java-gl");
    let apk = dir.join("java-gl.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let shot = dir.join("shot.png");
    let screenshot = format!("screenshot {}", shot.display());
    let activity = "simee.fixture.broadcasts.JavaGl";
    let args = [apk.to_str().expect("a path"), "--activity", activity, "--step", "observe", "--step", &screenshot];
    let (passed, v) = host_app(&[&args[..], more].concat());
    assert!(passed, "{v:#}");
    let texts = v["steps"][1]["texts"].as_array().expect("texts");
    let said = texts.iter().filter_map(Value::as_str).max_by_key(|t| t.len()).expect("a text");
    assert_eq!(said.lines().collect::<Vec<_>>(), JAVA_GL, "{v:#}");
    // The TextureView above, and a picture whose first row is the lower one, as OpenGL has it.
    for (at, color) in [((360, 360), [0, 255, 0]), ((360, 585), [0, 0, 255]), ((360, 735), [255, 0, 0])] {
        assert!(shows(&shot, at, color), "{color:?} at {at:?}");
    }
}

/// What JavaGl.kt says, as on an Android 16 emulator.
const JAVA_GL: &[&str] = &[
    "version: true, by GL10: true",
    "shader: [7, 0, 7], a log: true, source kept: true",
    "shader: [7, 1, 7], a log: false, source kept: true",
    "shader: [7, 1, 7], a log: false, source kept: true",
    "attribute: corner 1 at 3, uniforms: [picture, tint[0], turn], a type: true",
    "no such: -1, log: ''",
    "size: 720 x 300",
    "drawn: [-1, 0, 0, -1] [0, 0, -1, -1], error: 0",
    "too short: IllegalArgumentException, no array: IllegalArgumentException, before it: IllegalArgumentException, not direct: IllegalArgumentException",
    "wrong: true",
    "display: true, started: true 1, none now: true",
    "chose: true 1 [false, true, true]",
    "current: true, the same: true true",
    "width: 720, a long: 0 true, a fence: true true, an extension: true",
    "error: 0, shown: true",
    "ended: true true true true",
    "no surface: UnsupportedOperationException",
];

/// What is drawn into a SurfaceTexture, by a Canvas and by OpenGL, is a texture of the app's own OpenGL: which picture it has
/// and when, which way up, in one context and then in another, and what is refused.
#[test]
#[ignore = "needs host ART, a system image, simee's Android renderer and the SDK's aapt2 and a platform"]
fn an_app_has_a_surface_textures_pictures_in_its_own_opengl() {
    let Some(more) = opengl_runs() else { return };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-filming");
    let apk = dir.join("filming.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let args = [apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Filming", "--step", "observe"];
    let (passed, v) = host_app(&[&args[..], more].concat());
    assert!(passed, "{v:#}");
    let texts = v["steps"][0]["texts"][0].as_str().expect("a text");
    assert_eq!(texts.lines().collect::<Vec<_>>(), FILMING, "{v:#}");
}

/// What Filming.kt says, as on an Android 16 emulator.
const FILMING: &[&str] = &[
    "before: 1.000 0.000 0.000 0.000 0.000 1.000 0.000 0.000 0.000 0.000 1.000 0.000 0.000 0.000 0.000 1.000, 0",
    "nothing yet: nothing, bound: true, error: 0",
    "told: true",
    "bound: true, kept: true 2",
    "matrix: 1.000 0.000 0.000 0.000 0.000 -1.000 0.000 0.000 0.000 0.000 1.000 0.000 0.000 1.000 0.000 1.000, now: true, space: 0",
    "first: 255,0,0,255 0,0,255,255 255,255,0,255, error: 0",
    "not yet: 255,0,0,255 0,0,255,255 255,255,0,255, error: 0",
    "second: 0,255,0,255 0,0,0,255 255,255,0,255, error: 0",
    "the same: 0,255,0,255 0,0,0,255 255,255,0,255, error: 0, true",
    "smaller: 0,255,0,255 128,0,0,128 255,255,0,255, error: 0",
    "another context: IllegalStateException Unable to update texture contents (see logcat for details), RuntimeException Error during detachFromGLContext (see logcat for details)",
    "no context: IllegalStateException Unable to update texture contents (see logcat for details)",
    "attached twice: RuntimeException Error during attachToGLContext (see logcat for details)",
    "detached: false, nothing, RuntimeException Error during detachFromGLContext (see logcat for details)",
    "attached: true, 0,255,0,255 128,0,0,128 255,255,0,255, error: 0",
    "shown: true",
    "by OpenGL: 0,255,255,255 255,0,255,255 0,255,255,255, error: 0, space: 0",
    "released: RuntimeException Error during updateTexImage (see logcat for details), true",
    "apart: nothing, RuntimeException Error during detachFromGLContext (see logcat for details)",
    "drawn before: 255,0,0,255 0,0,255,255 255,255,0,255, error: 0",
];

/// A library that draws in its window with OpenGL ES: functions of each kind of call, and the picture the right way up.
#[test]
#[ignore = "needs host ART, a system image, simee's Android renderer and the SDK's aapt2 and a platform"]
fn an_app_draws_with_opengl() {
    let Some(more) = opengl_runs() else { return };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-opengl");
    let apk = dir.join("opengl.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let shot = dir.join("shot.png");
    let screenshot = format!("screenshot {}", shot.display());
    let args = [apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.OpenGl", "--step", &screenshot];
    let (passed, v) = host_app(&[&args[..], more].concat());
    let told = v.to_string();
    // Only a Mac can lack the renderer here: `opengl_runs` found it on Linux before the run.
    if !passed && cfg!(target_os = "macos") && told.contains("called the C function egl") {
        return eprintln!("skipped: simee's Android renderer isn't installed (emu -provision-renderer)");
    }
    assert!(passed, "{v:#}");
    let output = v["output"].as_str().unwrap_or_default();
    let lines: Vec<&str> = output.lines().filter_map(|l| l.split_once("simee.opengl: ")).map(|l| l.1).collect();
    assert_eq!(lines, OPENGL, "{output}");
    assert!(shows(&shot, (540, 600), [0, 255, 0]), "the upper half is green");
    assert!(shows(&shot, (540, 1800), [0, 0, 255]), "the lower half is blue");
}

/// What opengl.c says, as on an Android 16 emulator.
const OPENGL: &[&str] = &[
    "initialize: 1",
    "config: 1 1",
    "visual: 1 1",
    "current: 1, error 3000",
    "the same: 1",
    "size: 1",
    "version: OpenGL ES 3.1",
    "a function: 1 0",
    "shader: 1",
    "shader: 1",
    "a layer: 200",
    "a part: 1 2 3 4",
    "blitted: 200",
    "swap: 1",
    "left as it was: 1 7",
    "errors: 0 3000",
    "gone: 1",
];

/// Services that the manifest puts in other processes: one runs here, and one that can't start leaves the app running.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_service_of_another_process_fails_alone() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-apart");
    let apk = dir.join("apart.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let (passed, v) = host_app(&[
        apk.to_str().expect("a path"),
        "--activity",
        "simee.fixture.broadcasts.Apart",
        "--step",
        "swipe 500,1500 500,1490 500",
        "--step",
        "observe",
    ]);
    assert!(passed, "{v:#}");
    assert_eq!(v["steps"][1]["texts"][0], "Far: bound true\nBroken: bound true\nFar: connected true\n", "{v:#}");
    let listed = v.to_string();
    assert!(listed.contains("simee.fixture.broadcasts:broken") && !listed.contains("simee.fixture.broadcasts:far"), "{v:#}");
}

/// A permission that is given in the settings: denied at first, given by `--grant`, and one the manifest lacks ends the run.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_run_starts_with_the_permissions_it_is_given() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-granted");
    let apk = dir.join("granted.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let apk = apk.to_str().expect("a path");
    let (passed, v) = host_app(&[
        apk,
        "--activity",
        "simee.fixture.broadcasts.Granted",
        "--step",
        "observe",
        "--step",
        "tap Settings",
        "--step",
        "observe",
    ]);
    assert!(passed, "{v:#}");
    let texts = |v: &Value, step: usize| v["steps"][step]["texts"].to_string();
    assert!(texts(&v, 0).contains("files false, camera false") && texts(&v, 0).contains("shown first"), "{v:#}");
    assert!(texts(&v, 2).contains("files true, camera false"), "{v:#}");
    let both = ["android.permission.MANAGE_EXTERNAL_STORAGE", "android.permission.CAMERA"];
    let (passed, v) =
        host_app(&[apk, "--activity", "simee.fixture.broadcasts.Granted", "--grant", both[0], "--grant", both[1], "--step", "observe"]);
    assert!(passed && texts(&v, 0).contains("files true, camera true"), "{v:#}");
    // One the app asks for as its activity is made is given with the answer, not before.
    let (passed, v) = host_app(&[apk, "--activity", "simee.fixture.broadcasts.Permitted", "--step", "observe"]);
    assert!(passed && texts(&v, 0).contains("asked false, resumed false, answered true, resumed true"), "{v:#}");
    let (passed, v) = host_app(&[apk, "--grant", "android.permission.RECORD_AUDIO"]);
    assert!(!passed && v["error"].to_string().contains("doesn't ask for"), "{v:#}");
}

/// What the fixture's screen says of its PendingIntents, of the system's own package and of the phone, as an Android 16
/// emulator does.
const ASKED: &[&str] = &[
    "none yet: null",
    "a broadcast: [true, true, false, true, false, false, true]",
    "an activity: [true, true, true, false, false, false, false]",
    "a service: [true, true, false, false, true, false, true]",
    "a foreground service: [true, true, false, false, false, true, true]",
    "the same: [true, true, false, false]",
    "parceled: true",
    "neither: IllegalArgumentException",
    "open to all: IllegalArgumentException",
    "canceled: false canceled null",
    "as made: 1 null 5, true true 7",
    "filled in: 1 x 5, true true 7",
    "changed: 2 null 5, true true 7",
    "not changed: 1 null 5, true true 7",
    "once: 1 null 5, true true 7",
    "and no more: CanceledException",
    "a service started: service: 3 0 1",
    "own result: 9 1 y",
    "an activity's: -1 2",
];

/// The same screen's lines about the system and the phone, for any version of Android.
const PHONE: &[&str] = &[
    "its signers: (1, true)",
    "its permissions: true",
    "its uid: 1000",
    "signed alike: [-3, 0, -4]",
    "nobody: NameNotFoundException",
    "nobody's uid: NameNotFoundException",
    "number: true",
    "storage: [true, true]",
    "features: [true, true, true, true, true, true]",
    "screen on: true",
    "routes: [true, true]",
    "installed by: [null, com.android.shell, null]",
    "its services: [Working]",
    "touch: 3",
    "exact alarms: false",
    "playback session: 16",
    "switched off: [0, 0, false, 1, 1, false, 0, 0, false]",
    "all files: [false, false]",
    "operations: [1, 1, 3, 0, 0]",
    "fonts: [Roboto-Regular.ttf, true, true, true, false]",
    "pixels: [[0, -1, 0, 0, -1, true], [0, -1, 0, 0, -1, true]]",
    "pixels from the middle: [[0, 0, 0, 0, -1, 0, 0, -1, 0, 0, 0, 0, 0, 0, 0, 0], 8, [0, 0, 0, 0, -1, 0, 0, -1, 0], [0, -16776961, 0, 0], 2, 0, -16776961, 0, -2048]",
    "drawn: true 0",
    "kinds of file: [txt, jpg, mp3, image/webp, application/vnd.android.package-archive]",
    "web agent: true",
    "countries: [, ]",
    "services: [true, true, true, true, false, false]",
];

#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn an_app_asks_for_what_a_phone_has() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-asking");
    let apk = dir.join("asking.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let args = [apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Asking", "--step", "observe"];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let said = v["steps"][0]["texts"][0].as_str().unwrap_or_default();
    let lines: Vec<&str> = said.lines().collect();
    let missing: Vec<&&str> = ASKED.iter().chain(PHONE).filter(|l| !lines.contains(l)).collect();
    assert!(missing.is_empty(), "missing {missing:#?} in {said}");
    if cfg!(target_os = "macos") {
        assert!(lines.contains(&"kernel: [Linux, aarch64, Linux, Dalvik]"), "{said}");
    }

    // One built for Android 9 gets that version's rules: it needn't say whether another may change what it sends.
    let old = dir.join("old.apk");
    let manifest = std::fs::read_to_string(fixture().join("AndroidManifest.xml")).expect("the manifest");
    let manifest = manifest.replace("android:targetSdkVersion=\"36\"", "android:targetSdkVersion=\"28\"");
    std::fs::write(dir.join("AndroidManifest.xml"), manifest).expect("written");
    pack(&dir.join("AndroidManifest.xml"), &[("classes.dex", fixture().join("Broadcasts.dex"))], &old).expect("packed as before");
    let (passed, v) = host_app(&[old.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Asking", "--step", "observe"]);
    assert!(passed, "{v:#}");
    // Its first text is the title such an app's bar has.
    let said = v["steps"][0]["texts"].as_array().and_then(|t| t.last()).and_then(|t| t.as_str()).unwrap_or_default();
    for line in ["neither: PendingIntent{", "open to all: PendingIntent{"] {
        assert!(said.lines().any(|l| l.starts_with(line)), "{line}: {said}");
    }
}

/// What the fixture's screen says of the keys it keeps: what an Android 16 emulator says, but that the image's crypto
/// library makes no Ed25519 key, and that no certificate vouches for a key where there is no hardware to.
const KEYS: &[&str] = &[
    "providers: [AndroidNSSP, AndroidOpenSSL, CertPathProvider, AndroidKeyStoreBCWorkaround, BC, HarmonyJSSE, AndroidKeyStore]",
    "AES/GCM/NoPadding: 12 34 true",
    "AES/CBC/PKCS7Padding: 16 32 true",
    "AES/CTR/NoPadding: 16 18 true",
    "signed beside: 100000",
    "changed: AEADBadTagException 10",
    "too short: IllegalBlockSizeException 13",
    "own IV: InvalidAlgorithmParameterException",
    "no whole block: IllegalBlockSizeException 13",
    "bad padding: BadPaddingException 10",
    "another mode: InvalidKeyException 13",
    "shown: null",
    "told: 256 1 3 [CBC, CTR, GCM] [NoPadding, PKCS7Padding] [] [] false -1",
    "kept by: 0 false",
    "only reads: InvalidKeyException 13",
    "HMAC: true 60a3043b472e16d3",
    "given: f29000b62a499fd0a9f39a6add2e7780",
    "later: KeyNotYetValidException",
    "over: KeyExpiredException",
    "once: false KeyPermanentlyInvalidatedException",
    "StrongBox: StrongBoxUnavailableException 12",
    "asks its owner: InvalidAlgorithmParameterException",
    "SHA256withECDSA: true false",
    "SHA512withECDSA: true false",
    "another digest: InvalidKeyException 13",
    "EC told: 256 1 12 [] [] [] [NONE, SHA-256, SHA-512] false -1",
    "certificate: 3 1 CN=Fake CN=Fake 0 2461449600000 SHA256withECDSA 0 true 1",
    "ECDH: 32 true",
    "Ed25519: ProviderException 12",
    "XDH: XDH",
    "vouched for: ProviderException 10",
    "SHA256withRSA: true false",
    "SHA256withRSA/PSS: true false",
    "SHA512withRSA/PSS: true false",
    "RSA/ECB/PKCS1Padding: true",
    "RSA/ECB/OAEPWithSHA-256AndMGF1Padding: true",
    "not sealed: IllegalBlockSizeException 10",
    "RSA told: 2048 1 3 [] [OAEPPadding, PKCS1Padding] [] [SHA-1, SHA-256] false -1",
    "a pair given: true",
    "names: [aes, agree, ec, ecb, given, later, mac, opens, over, reads, rsa, x]",
    "kinds: [true, false, true, false, null]",
    "a certificate: [true, false, null, rsa]",
    "deleted: false KeyPermanentlyInvalidatedException",
    "left: (12, 0)",
    "digest aee7eb63",
];

/// Keys of every kind are made, given, used, refused and deleted as on a phone with Android's key storage.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn keys_are_kept_as_on_a_phone() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-keeping");
    let apk = dir.join("keeping.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    let args = [apk.to_str().expect("a path"), "--activity", "simee.fixture.broadcasts.Keeping", "--step", "observe"];
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    let texts = v["steps"][0]["texts"].as_array().expect("texts");
    let said = texts.iter().filter_map(Value::as_str).find(|t| t.starts_with("providers")).expect("the answers");
    assert_eq!(said.lines().collect::<Vec<_>>(), KEYS, "{v:#}");
    let unread = |l: &Value| l.as_array().is_some_and(|l| l.iter().any(|s| s["name"].as_str().is_some_and(|n| n.contains("keystore"))));
    assert!(!unread(&v["stood_in"]) && !unread(&v["steps"][0]["stood_in"]), "every call was answered: {v:#}");
}

/// An app finds its own content provider by each of its names, with the metadata AndroidX's FileProvider asks for, and
/// the size of /data; the same when another activity of its starts the screen and ends.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_content_provider_is_found_by_name() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-sharing");
    let apk = dir.join("sharing.apk");
    if broadcasts(&apk).is_none() {
        return eprintln!("skipped: no aapt2 or platform in the SDK");
    }
    for from in ["Sharing", "Forwarding"] {
        let args = [apk.to_str().expect("a path"), "--activity", &format!("simee.fixture.broadcasts.{from}"), "--step", "observe"];
        let (passed, v) = host_app(&args);
        assert!(passed, "{v:#}");
        let texts = v["steps"][0]["texts"].as_array().expect("texts");
        assert!(texts.iter().any(|t| t == "PROVIDERS: [shared, shared, null], true, true, true, true"), "{v:#}");
        assert!(v["output"].as_str().is_some_and(|o| o.contains("toast: a word")), "{v:#}");
    }
}

/// Code in a split of a bundle is found, and a library in another, as the parts of one installed app.
#[test]
#[ignore = "needs host ART, a system image and the SDK's aapt2 and a platform"]
fn a_bundle_is_one_app() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-bundle");
    let split = |name: &str| {
        let path = dir.join(format!("{name}.xml"));
        let text = format!(
            "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" package=\"simee.fixture.broadcasts\" split=\"{name}\">\
             <application android:hasCode=\"{}\" /></manifest>",
            name == "code"
        );
        std::fs::write(&path, text).expect("written");
        path
    };
    let library = fixture().join("../../../emu-elfload/src/tests/libfixture.so");
    let parts = [
        ("base.apk", fixture().join("AndroidManifest.xml"), vec![]),
        ("split_code.apk", split("code"), vec![("classes.dex", fixture().join("Broadcasts.dex"))]),
        ("split_config.arm64_v8a.apk", split("config.arm64_v8a"), vec![("lib/arm64-v8a/libfixture.so", library)]),
    ];
    let bundle = dir.join("app.apkm");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&bundle).expect("a bundle"));
    for (name, manifest, files) in parts {
        let apk = dir.join(name);
        if pack(&manifest, &files, &apk).is_none() {
            return eprintln!("skipped: no aapt2 or platform in the SDK");
        }
        zip.start_file(name, zip::write::SimpleFileOptions::default()).expect("an entry");
        std::io::copy(&mut std::fs::File::open(&apk).expect("the APK"), &mut zip).expect("copied");
    }
    zip.finish().expect("written");
    let (passed, v) = host_app(&[bundle.to_str().expect("a path"), "--step", "observe"]);
    assert!(passed, "{v:#}");
    let texts = v["steps"][0]["texts"].as_array().expect("texts");
    let library = if cfg!(target_os = "macos") { "LIBRARY: 42" } else { "LIBRARY: not loaded" };
    assert!(texts.iter().any(|t| t == library), "{v:#}");
}

/// A server on 127.0.0.1 and ::1 that answers every line of a connection with "got " before it, and keeps the connection;
/// the line "load" it answers with 1,000,000 bytes.
fn keeping_echo() -> u16 {
    use std::io::{BufRead as _, BufReader, Write as _};
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = tcp.local_addr().expect("bound").port();
    let six = std::net::TcpListener::bind(("::1", port)).expect("the same port on ::1");
    let udp = std::net::UdpSocket::bind(("127.0.0.1", port)).expect("the same port");
    std::thread::spawn(move || {
        let mut b = [0; 64];
        while let Ok((n, from)) = udp.recv_from(&mut b) {
            let _ = udp.send_to(&[b"got ", &b[..n]].concat(), from);
        }
    });
    for listener in [tcp, six] {
        std::thread::spawn(move || {
            for one in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    for line in BufReader::new(&one).lines() {
                        let Ok(line) = line else { break };
                        let answer = if line == "load" { vec![b'x'; 1_000_000] } else { format!("got {line}\n").into_bytes() };
                        let _ = (&one).write_all(&answer);
                    }
                });
            }
        });
    }
    port
}

/// The lines of the fixture's screen at step `i`.
fn said_at(v: &Value, i: usize) -> Vec<String> {
    let texts = v["steps"][i]["texts"].as_array().into_iter().flatten().filter_map(Value::as_str);
    texts.filter(|t| t.starts_with("SHAPING")).flat_map(str::lines).map(str::to_owned).collect()
}

/// The shaping fixture, packed with where its server is.
fn shaping_apk(dir: &sim_core::scratch::Scratch, port: u16, host: &str) -> PathBuf {
    std::fs::write(dir.join("port"), port.to_string()).expect("written");
    std::fs::write(dir.join("host"), host).expect("written");
    let apk = dir.join("app.apk");
    let files = [
        ("classes.dex", fixture().join("Broadcasts.dex")),
        ("assets/port", dir.join("port")),
        ("assets/host", dir.join("host")),
        ("lib/arm64-v8a/libnetwork.so", fixture().join("libnetwork.so")),
        ("lib/x86_64/libnetwork.so", fixture().join("libnetwork.x86_64.so")),
    ];
    pack(&fixture().join("AndroidManifest.xml"), &files, &apk).expect("an APK");
    apk
}

/// The shaping fixture, packed with the server's port, and a run of it with `hosts` for its names.
fn shaping(dir: &sim_core::scratch::Scratch, hosts: Value) -> impl Fn(&[&str], &[&str]) -> Value {
    let apk = shaping_apk(dir, keeping_echo(), "127.0.0.1");
    let dns = json!({"hosts": hosts}).to_string();
    move |more: &[&str], steps: &[&str]| {
        let mut simee = Command::new(env!("CARGO_BIN_EXE_simee"));
        simee.arg("host-app").arg(&apk).args(["--activity", "simee.fixture.broadcasts.Shaping", "--json", "--no-sandbox", "--dns", &dns]);
        simee.args(more);
        for step in steps {
            simee.args(["--step", step]);
        }
        let out = simee.output().expect("simee runs");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)))
    }
}

/// The last line of the fixture's screen at step `i` that starts with `what`, after it.
fn last_said(v: &Value, i: usize, what: &str) -> String {
    let lines = said_at(v, i);
    let found = lines.iter().rev().find_map(|l| l.strip_prefix(what));
    found.unwrap_or_else(|| panic!("step {i} lacks {what:?}: {lines:#?}\n{v:#}")).trim().to_owned()
}

/// Latency, rate, loss, `fail` and `rules` (#6177), seen from Java, Kotlin and the app's own library, against a server on
/// this host.
#[test]
#[ignore = "needs host ART, a system image and the SDK's build tools"]
fn the_network_is_shaped() {
    let Some(_) = sdk() else { return };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-shaped");
    let hosts = json!({"api.simee.invalid": "127.0.0.1", "a.simee.invalid": "::1", "b.simee.invalid": "127.0.0.1"});
    let run = shaping(&dir, hosts);
    let number = |v: &Value, i: usize, what: &str| last_said(v, i, what).parse::<f64>().unwrap_or_else(|e| panic!("{what}: {e}: {v:#}"));

    // What an answer takes unshaped, then with 500 ms more: one round trip, and on a new connection two.
    let v = run(&[], &["tap Open", "tap Time", "network latency_ms=500", "tap Time"]);
    for (what, round_trips) in [("time java ", 1.0), ("time lib ", 1.0), ("time fresh ", 2.0)] {
        let added = number(&v, 3, what) - number(&v, 1, what);
        let want = 500.0 * round_trips;
        assert!((added - want).abs() <= want / 10.0, "{what}: {added} ms added, not {want}: {v:#}");
    }
    assert_eq!(v["steps"][3]["network"]["profile"]["latency_ms"], 500, "{v:#}");
    assert_eq!(v["steps"][1].get("network"), None, "{v:#}");

    // 1,000,000 bytes at 256 kbit/s are 31.25 s.
    // The tap blocks the app's main thread for both, so what it says is on the screen once another step has run the app.
    let v = run(&["--network-shape", r#"{"down_kbps": 256}"#, "--timeout-s", "200"], &["tap Load", "tap State"]);
    for what in ["load java ", "load lib "] {
        let took = number(&v, 1, what);
        assert!((took - 31_250.0).abs() <= 3_125.0, "{what}: {took} ms: {v:#}");
    }

    // Every datagram dropped, then none.
    let v = run(&["--network-shape", r#"{"loss_pct": 100}"#], &["tap Drop", "network loss_pct=0", "tap Drop"]);
    for what in ["drop java ", "drop lib "] {
        assert_eq!((number(&v, 0, what), number(&v, 2, what)), (0.0, 20.0), "{what}: {v:#}");
    }

    // Two lookups of one host fail, and then it answers.
    let fail = r#"network fail={"kind":"dns","host":"api.simee.invalid","limit":2}"#;
    let v = run(&[], &[fail, "tap Look", fail, "tap LookLib"]);
    assert_eq!(last_said(&v, 1, "look java "), "UnknownHostException UnknownHostException 127.0.0.1", "{v:#}");
    assert_eq!(last_said(&v, 3, "look lib "), "1 1 0", "{v:#}");
    for i in [1, 3] {
        assert_eq!(v["steps"][i]["network"]["hits"], 2, "{v:#}");
        assert_eq!(v["steps"][i]["network"]["fail"]["ended"], true, "{v:#}");
    }

    // One host stays online: the phone keeps its network, and only the others can't be reached.
    let rules = r#"network offline=true rules=[{"pattern":"a.simee.invalid","offline":false}]"#;
    let v = run(&[], &[rules, "tap State", "tap Hosts"]);
    assert!(last_said(&v, 1, "state ").starts_with("active true"), "{v:#}");
    assert_eq!(last_said(&v, 2, "host a.simee.invalid "), "got h", "{v:#}");
    assert_eq!(last_said(&v, 2, "host b.simee.invalid "), "UnknownHostException", "{v:#}");
    assert_eq!(last_said(&v, 2, "host 127.0.0.1 "), "ConnectException", "{v:#}");

    // Three connections are refused, then the server answers. Datagrams are not connections.
    let refused = r#"network fail={"kind":"refused","host":"127.0.0.1","limit":3}"#;
    let v = run(&[], &[refused, "tap Ask", "tap Ask"]);
    for line in ["ask java got a", "ask nio connected"] {
        assert!(said_at(&v, 2).iter().any(|l| l == line), "{line}: {v:#}");
    }
    let first = said_at(&v, 1);
    for line in ["ask java ConnectException", "ask nio ConnectException", "ask udp sent", "ask lib tcp errno 111; udp got lib; name 0"] {
        assert!(first.iter().any(|l| l == line), "{line}: {first:#?}");
    }
    assert_eq!(v["steps"][1]["network"]["hits"], 3, "{v:#}");
    assert_eq!(v["steps"][1]["network"]["fail"]["ended"], true, "{v:#}");

    // A step that is refused ends the run at it.
    let v = run(&[], &["tap State", "network loss_pct=200", "tap State"]);
    assert_eq!(v["status"], "step_failed", "{v:#}");
    assert!(v["error"].as_str().is_some_and(|e| e.contains("out of range")), "{v:#}");
    assert_eq!(v["steps"].as_array().map(Vec::len), Some(2), "{v:#}");
}

/// The same fixture and steps on an emulator under `network_shape {offline: true}` and back (#6177): what the app is told
/// and how its connections end and fail have to be the same. `SIMEE_E2E_HOST_APP_EMULATOR` is the serial of a booted one,
/// Android 16 as host_app's image is; without it this compares nothing. A Mac's test only: CI has no emulator here.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs host ART, a system image, the SDK's build tools, a JDK and a booted emulator"]
fn offline_is_to_the_app_what_it_is_on_an_emulator() {
    let Some(serial) = std::env::var("SIMEE_E2E_HOST_APP_EMULATOR").ok().filter(|s| !s.is_empty()) else {
        return eprintln!("not run: SIMEE_E2E_HOST_APP_EMULATOR names no emulator");
    };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-emulator");
    let port = keeping_echo();

    // host_app, with the server on this computer as the phone's own address.
    let apk = shaping_apk(&dir, port, "127.0.0.1");
    let mut simee = Command::new(env!("CARGO_BIN_EXE_simee"));
    simee.arg("host-app").arg(&apk).args(["--activity", "simee.fixture.broadcasts.Shaping", "--json", "--no-sandbox"]);
    for step in ["tap Open", "network offline", "tap Rest", "tap Ask", "tap State", "network online", "tap State"] {
        simee.args(["--step", step]);
    }
    let out = simee.output().expect("simee runs");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    let ours = told(&said_at(&v, 6));

    // The emulator, which reaches this computer at 10.0.2.2.
    let adb = sdk_root().expect("an SDK").join("platform-tools/adb");
    let adb = |args: &[&str]| {
        let out = Command::new(&adb).args(["-s", &serial]).args(args).output().expect("adb runs");
        assert!(out.status.success(), "adb {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let shape = |offline: bool| {
        let params = json!({"device": serial, "offline": offline}).to_string();
        let out = Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(["call", "--in-process", "network_shape", &params])
            .output()
            .expect("simee runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    // A phone whose user once turned Wi-Fi on in flight mode keeps it on in the next one (Android's `WifiStateApm`), and
    // such a device stays online under `offline`. Turning it off in flight mode once is how that is undone.
    adb(&["shell", "cmd connectivity airplane-mode enable; sleep 3; svc wifi disable; sleep 3"]);
    shape(false);
    adb(&["shell", "svc wifi enable; sleep 10"]);
    let apk = signed(&dir, &shaping_apk(&dir, port, "10.0.2.2"));
    // One a run that failed left is signed with that run's key, which no other replaces.
    adb(&["shell", "pm uninstall simee.fixture.broadcasts || true"]);
    adb(&["install", "-r", apk.to_str().expect("a path")]);
    adb(&["shell", "am", "force-stop", "simee.fixture.broadcasts"]);
    adb(&["shell", "am", "start", "-W", "-n", "simee.fixture.broadcasts/.Shaping"]);
    // The screen's nodes, once one of them has `what`.
    let shown = |what: &str| {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            adb(&["shell", "uiautomator", "dump", "/sdcard/simee-shaping.xml"]);
            let tree = adb(&["shell", "cat", "/sdcard/simee-shaping.xml"]).replace("&#10;", "\n");
            if tree.contains(what) {
                return tree;
            }
            assert!(std::time::Instant::now() < until, "no {what:?} on the emulator: {tree}");
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    };
    let tap = |button: &str| {
        let tree = shown(&format!("text=\"{button}\""));
        let node = tree.split("<node").find(|n| n.contains(&format!("text=\"{button}\""))).expect("the button");
        let bounds = node.split("bounds=\"").nth(1).and_then(|b| b.split('"').next()).expect("bounds");
        let n: Vec<u32> = bounds.split(['[', ',', ']']).filter_map(|p| p.parse().ok()).collect();
        adb(&["shell", "input", "tap", &((n[0] + n[2]) / 2).to_string(), &((n[1] + n[3]) / 2).to_string()]);
    };
    shown("callback validated true");
    tap("Open");
    shown("held lib ");
    shape(true);
    shown("callback lost");
    std::thread::sleep(std::time::Duration::from_secs(3));
    tap("Rest");
    shown("rest lib ");
    tap("Ask");
    shown("ask lib ");
    tap("State");
    shown("state active false");
    shape(false);
    shown("state active false");
    std::thread::sleep(std::time::Duration::from_secs(15));
    tap("State");
    let tree = shown("state active true");
    let text = tree.split("text=\"").find(|t| t.starts_with("SHAPING")).and_then(|t| t.split('"').next()).expect("the lines");
    let theirs = told(&text.lines().map(str::to_owned).collect::<Vec<_>>());
    adb(&["shell", "rm", "/sdcard/simee-shaping.xml"]);
    adb(&["uninstall", "simee.fixture.broadcasts"]);

    println!("host_app: {ours:#?}\nthe emulator: {theirs:#?}");
    assert_eq!(ours, theirs);
}

/// What of the fixture's lines the two are held to: each kind in its order, and of the callbacks a repeat once, as how
/// often capabilities change is the network's affair.
#[cfg(target_os = "macos")]
fn told(lines: &[String]) -> Vec<(&'static str, Vec<String>)> {
    ["callback ", "broadcast ", "state ", "held ", "rest ", "ask "]
        .map(|kind| {
            let mut of: Vec<String> = lines.iter().filter(|l| l.starts_with(kind)).cloned().collect();
            of.dedup();
            (kind, of)
        })
        .to_vec()
}

/// The APK signed with a key made for this run, which an emulator asks for.
fn signed(dir: &sim_core::scratch::Scratch, apk: &Path) -> PathBuf {
    let tools = aapt2().expect("build tools").parent().expect("their folder").to_owned();
    let run = |command: &mut Command| {
        let out = command.output().unwrap_or_else(|e| panic!("{command:?}: {e}"));
        assert!(out.status.success(), "{command:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    let (keys, aligned) = (dir.join("test.keystore"), dir.join("signed.apk"));
    run(Command::new("keytool").arg("-genkeypair").arg("-keystore").arg(&keys).args([
        "-storepass",
        "android",
        "-keypass",
        "android",
        "-alias",
        "test",
        "-keyalg",
        "RSA",
        "-keysize",
        "2048",
        "-validity",
        "1",
        "-dname",
        "CN=test",
    ]));
    run(Command::new(tools.join("zipalign")).args(["-f", "-p", "4"]).arg(apk).arg(&aligned));
    run(Command::new(tools.join("apksigner")).arg("sign").arg("--ks").arg(&keys).args(["--ks-pass", "pass:android"]).arg(&aligned));
    aligned
}

/// The network goes and comes back between two steps (#6177), for Java, Kotlin and the app's own library, against a
/// server on this host.
#[test]
#[ignore = "needs host ART, a system image and the SDK's build tools"]
fn the_network_goes_and_comes_back() {
    let Some(_) = sdk() else { return };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-shaping");
    let run = shaping(&dir, json!({"api.simee.invalid": "127.0.0.1"}));
    let steps = [
        "tap State",
        "tap Open",
        "tap Ask",
        "network offline",
        "tap Rest",
        "tap State",
        "tap Ask",
        "network online",
        "tap State",
        "tap Ask",
    ];
    let v = run(&[], &steps);
    let lines = said_at(&v, steps.len() - 1);
    // What each step added to the screen.
    let added = |i: usize| said_at(&v, i)[if i == 0 { 1 } else { said_at(&v, i - 1).len() }..].to_vec();
    let has =
        |i: usize, want: &str| assert!(added(i).iter().any(|l| l.contains(want)), "step {i} lacks {want:?}: {:#?}\n{lines:#?}", added(i));
    has(0, "state active true, info true, validated true, flight 0, sticky gone false");
    for want in ["held java got java", "held nio got nio", "held lib got lib"] {
        has(1, want);
    }
    let online = ["ask java got a", "ask nio connected", "ask udp sent", "ask name 127.0.0.1", "ask lib tcp got lib; udp got lib; name 0"];
    for want in online {
        has(2, want);
    }
    for want in ["callback lost", "broadcast flight true"] {
        has(3, want);
    }
    // Every connection held open is over: a read sees the end of the stream.
    for want in ["rest java SocketException", "rest nio IOException", "rest lib errno 103"] {
        has(4, want);
    }
    has(5, "state active false, info null, validated null, flight 1, sticky gone true");
    for want in [
        "ask java ConnectException",
        "ask nio ConnectException",
        "ask udp ",
        "ask nio udp SocketException",
        "ask name UnknownHostException",
        "ask lib tcp errno 101; udp errno 101; name 7",
    ] {
        has(6, want);
    }
    assert!(!added(6).iter().any(|l| l == "ask udp sent"), "{:#?}", added(6));
    for want in ["callback available", "callback validated true", "broadcast flight false"] {
        has(7, want);
    }
    has(8, "state active true, info true, validated true, flight 0, sticky gone false");
    for want in online {
        has(9, want);
    }
    let profile = |i: usize| v["steps"][i]["network"]["profile"]["offline"].clone();
    assert_eq!((profile(2), profile(3), profile(6), profile(7)), (Value::Null, json!(true), json!(true), json!(false)), "{v:#}");

    // Started with the network gone, and given back.
    let v = run(&["--network-shape", r#"{"preset": "offline"}"#], &["tap State", "tap Ask", "network online", "tap State", "tap Ask"]);
    let lines = said_at(&v, 4);
    assert!(lines.iter().any(|l| l == "state active false, info null, validated null, flight 1, sticky gone true"), "{lines:#?}");
    for want in [
        "ask java ConnectException",
        "callback available",
        "state active true, info true, validated true, flight 0, sticky gone false",
        "ask java got a",
    ] {
        assert!(lines.iter().any(|l| l.contains(want)), "{want}: {lines:#?}");
    }
    let lost = lines.iter().position(|l| l == "callback available");
    let asked = lines.iter().position(|l| l.starts_with("ask java ConnectException"));
    assert!(asked < lost, "no network was given at the start: {lines:#?}");
    assert_eq!(v["steps"][0]["network"]["profile"]["offline"], true);
}

/// Temporary: what a frame takes on this host, by screen and size (#6477).
#[test]
#[ignore = "a measurement"]
fn zz_frames_measured() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let (up, down) = ("swipe 540,1900 540,500 1500", "swipe 540,500 540,1900 1500");
    for (name, way) in
        [("demos list", vec!["tap Demos"]), ("tap tab", vec!["tap Discover"]), ("media tab", vec!["tap Discover", "tap Media"])]
    {
        for size in [0, 1280, 720] {
            let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-measure");
            let mut steps = vec!["tap Skip", "tap Continue as Guest"];
            steps.extend(&way);
            for _ in 0..4 {
                steps.extend([up, down]);
            }
            let p = json!({"apk": apk, "steps": steps, "record": true, "video": {"fps": 60, "max_size": size}, "timeout_s": 300});
            let t = std::time::Instant::now();
            let out = Command::new(env!("CARGO_BIN_EXE_simee"))
                .args(["--in-process", "call", "host_app", &p.to_string()])
                .env("SIMEE_PERF_DIR", &*dir)
                .output()
                .expect("simee runs");
            let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
                println!("MM {name} {size}: {}", String::from_utf8_lossy(&out.stderr));
                continue;
            };
            let v = if v["result"].is_object() { v["result"].clone() } else { v };
            let rows: Vec<Vec<u64>> = v["output"]
                .as_str()
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.strip_prefix("TT "))
                .map(|l| l.split(' ').filter_map(|n| n.parse().ok()).collect::<Vec<u64>>())
                .filter(|r| r.len() == 5)
                .collect();
            let rows = &rows[rows.len().min(20)..];
            let of = |i: usize, q: usize| {
                let mut a: Vec<u64> = rows.iter().map(|r| r[i]).collect();
                a.sort_unstable();
                a.get(a.len() * q / 100).copied().unwrap_or(0) as f64 / 1000.0
            };
            let said: Vec<String> = ["app", "record", "held up", "raster", "copy"]
                .iter()
                .enumerate()
                .map(|(i, n)| format!("{n} {:.1}/{:.1}", of(i, 50), of(i, 95)))
                .collect();
            println!(
                "MM {name} {size}: {} {} {} rec {} ms p50/p95 of {}: {} ({:.0} s)",
                v["status"],
                v["error"],
                v["frames"],
                v["recording"],
                rows.len(),
                said.join(", "),
                t.elapsed().as_secs_f64()
            );
        }
    }
}
