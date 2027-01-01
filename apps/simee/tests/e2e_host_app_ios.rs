//! `simee host-app` for iOS end to end: simee's own Playground, built for the simulator, walked through its 26 screens on each iOS version
//! that `host_app` takes, with no simulator booted. Skipped unless `SIMEE_E2E_HOST_APP_IOS` names the `.app`.
//!
//! With `SIMEE_E2E_HOST_APP_IOS_SIMS` it also compares each screen's elements and picture with a booted simulator that has the Playground
//! installed: `VERSION=UDID`, several with commas, an iPhone 17 Pro each. Make one for the test: it is left on the last screen.
//!
//! ```text
//! SIMEE_E2E_HOST_APP_IOS=/path/to/Playground.app SIMEE_E2E_HOST_APP_IOS_SIMS=27.2=UDID,26.5=UDID \
//!   cargo nextest run -p simee --test e2e_host_app_ios --run-ignored all --no-capture
//! ```
#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use sim_core::frame::decode_png;
use sim_core::host_app_ios::WALKED;

/// The app's tabs, which are screens of their own.
const TABS: [&str; 3] = ["Demos", "Files", "Settings"];
/// A tab or a row of the Demos tab, and what its screen can't have in common with a simulator's (empty: nothing).
const ROWS: [(&str, &str); 26] = [
    ("SDK Status", ""),
    ("Error Tracking", ""),
    ("Biometrics", ""),
    ("Network Tracking", ""),
    ("StoreKit", "the store's error"),
    ("Scroll Performance", ""),
    ("Animations", "an icon that never stops turning"),
    ("Heavy Computation", ""),
    ("Forms & Input", ""),
    ("Alerts & Sheets", ""),
    ("Tap At Targets", ""),
    ("Accessibility", ""),
    ("Custom Rotors", ""),
    ("Semantic Links (SwiftUI)", ""),
    ("Semantic Links (Cross-Owner)", ""),
    ("Paste Targets", ""),
    ("Status Sheet", ""),
    ("Share Text", "the share sheet, which isn't available"),
    ("Semantic Links (UIKit)", ""),
    ("Device Events", ""),
    ("State Restoration", ""),
    ("Nested Selection", ""),
    ("Hierarchy Debug", ""),
    ("Demos", ""),
    ("Files", ""),
    ("Settings", ""),
];
const SWIPE: &str = "swipe 600,1900 600,1100 800";

fn app() -> Option<String> {
    let app = std::env::var("SIMEE_E2E_HOST_APP_IOS").ok();
    if app.is_none() {
        eprintln!("skipped: SIMEE_E2E_HOST_APP_IOS isn't set");
    }
    app
}

fn simee(args: &[&str]) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_simee")).args(args).output().expect("simee runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let v = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}\n{}", String::from_utf8_lossy(&out.stderr)));
    (out.status.success(), v)
}

/// The answer of a run on iOS `version`, with whether it exited 0.
fn host_app(app: &str, version: &str, steps: &[String], more: &[&str]) -> (bool, Value) {
    let mut args = vec!["host-app", app, "--runtime", version, "--json"];
    args.extend(more);
    for s in steps {
        args.extend(["--step", s]);
    }
    simee(&args)
}

fn call(method: &str, p: &Value) -> Value {
    let (ok, v) = simee(&["call", method, &p.to_string()]);
    assert!(ok, "{method} {p}: {v:#}");
    v
}

/// Whether the text a row's element says is `row`'s, alone or as its first line.
fn is_row(e: &Value, row: &str) -> bool {
    let label = e["label"].as_str().unwrap_or_default();
    label == row || label.strip_prefix(row).is_some_and(|rest| rest.starts_with(", "))
}

/// Whether the middle of `e` is clear of the navigation and tab bars.
fn in_reach(e: &Value) -> bool {
    let of = |k: &str| e["bounds"][k].as_i64().unwrap_or(0);
    (450..2200).contains(&(of("y") + of("height") / 2))
}

/// The steps that open each row: the Demos tab, as many swipes as bring it into reach, a tap.
fn ways(app: &str, version: &str) -> Vec<Vec<String>> {
    let mut steps = vec!["tap Demos".to_owned(), "observe".to_owned()];
    for _ in 0..5 {
        steps.extend([SWIPE.to_owned(), "observe".to_owned()]);
    }
    let (ok, v) = host_app(app, version, &steps, &[]);
    assert!(ok, "{v:#}");
    let seen: Vec<&Vec<Value>> = v["steps"].as_array().expect("steps").iter().filter_map(|s| s["elements"].as_array()).collect();
    ROWS.iter()
        .map(|(row, _)| {
            if TABS.contains(row) {
                return vec![format!("tap {row}")];
            }
            let swipes = seen.iter().position(|e| e.iter().any(|e| is_row(e, row) && in_reach(e)));
            let swipes = swipes.unwrap_or_else(|| panic!("no row says {row:?} on iOS {version}"));
            let mut way = vec!["tap Demos".to_owned()];
            way.extend(std::iter::repeat_n(SWIPE.to_owned(), swipes));
            way.push(format!("tap {row}"));
            way
        })
        .collect()
}

/// What a person would notice of each element: what it says and where it is, leaving out the bars that the system draws.
fn elements(all: &[Value]) -> Vec<(String, [i64; 4])> {
    all.iter()
        .filter_map(|e| {
            let said = ["label", "value", "identifier"].map(|k| e[k].as_str().unwrap_or_default());
            let b = ["x", "y", "width", "height"].map(|k| e["bounds"][k].as_i64().unwrap_or(0));
            (said.iter().any(|s| !s.is_empty()) && b[1] >= 150).then(|| (said.join("|"), b))
        })
        .collect()
}

fn flat(node: &Value, out: &mut Vec<Value>) {
    out.push(node.clone());
    node["children"].as_array().into_iter().flatten().for_each(|c| flat(c, out));
}

/// The elements of `a` that `b` hasn't got within 2 points.
fn missing<'a>(a: &'a [(String, [i64; 4])], b: &[(String, [i64; 4])]) -> Vec<&'a (String, [i64; 4])> {
    a.iter().filter(|(said, at)| !b.iter().any(|(s, to)| s == said && at.iter().zip(to).all(|(x, y)| (x - y).abs() <= 6))).collect()
}

/// The mean difference per pixel of two pictures, 0 to 255, without the status and home bars, and the share of pixels over 32.
fn difference(a: &Path, b: &Path) -> (f64, f64) {
    let read = |p: &Path| {
        // A simulator's screenshot is tagged with the display's color space.
        let to = p.with_extension("srgb.png");
        let profile = "/System/Library/ColorSync/Profiles/sRGB Profile.icc";
        let said = Command::new("/usr/bin/sips").args(["--matchTo", profile]).arg(p).arg("--out").arg(&to).output().expect("sips");
        assert!(said.status.success(), "{said:?}");
        decode_png(&std::fs::read(to).expect("a picture")).expect("a PNG")
    };
    let (a, b) = (read(a), read(b));
    assert_eq!((a.width, a.height), (b.width, b.height));
    let row = a.width as usize * 4;
    let body = 190 * row..(a.height as usize - 120) * row;
    let (mut sum, mut far, mut n) = (0u64, 0u64, 0u64);
    for (x, y) in a.rgba[body.clone()].as_chunks::<4>().0.iter().zip(b.rgba[body].as_chunks::<4>().0) {
        let d = (0..3).map(|i| x[i].abs_diff(y[i])).max().unwrap_or(0);
        sum += u64::from(d);
        far += u64::from(d > 32);
        n += 1;
    }
    (sum as f64 / n as f64, far as f64 / n as f64)
}

/// The same screen in the simulator: its elements, and its picture in `png`.
fn simulated(udid: &str, row: &str, png: &Path) -> Vec<Value> {
    let bundle = "dev.jasonpearson.automobile.Playground";
    call("launch", &json!({"device": udid, "bundle_id": bundle, "restart": true}));
    let tap = |text: &str| call("tap", &json!({"device": udid, "selector": {"text": text}, "search_ms": 10000}));
    tap(if TABS.contains(&row) { row } else { "Demos" });
    if !TABS.contains(&row) {
        call("swipe", &json!({"device": udid, "direction": "up", "look_for": {"text": row, "match": "contains"}}));
        call("tap", &json!({"device": udid, "selector": {"text": row, "match": "contains"}}));
    }
    let look = || {
        let v = call("observe", &json!({"device": udid}));
        let mut all = Vec::new();
        v["windows"].as_array().into_iter().flatten().for_each(|w| flat(&w["root"], &mut all));
        all
    };
    // Still once two looks half a second apart say the same.
    let mut out = look();
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let again = look();
        let still = elements(&again) == elements(&out);
        out = again;
        if still {
            break;
        }
    }
    let shot = Command::new("xcrun").args(["simctl", "io", udid, "screenshot"]).arg(png).output().expect("simctl");
    assert!(shot.status.success(), "{shot:?}");
    out
}

#[test]
#[ignore = "needs an Apple silicon Mac with Xcode, an iOS runtime that host_app takes and the Playground in SIMEE_E2E_HOST_APP_IOS"]
fn the_playgrounds_screens_are_walked_and_match_a_simulator() {
    let Some(app) = app() else { return };
    let sims = std::env::var("SIMEE_E2E_HOST_APP_IOS_SIMS").unwrap_or_default();
    let sim = |version: &str| sims.split(',').find_map(|s| s.split_once('=').filter(|(v, _)| *v == version).map(|(_, udid)| udid));
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios");
    let mut wrong = Vec::new();
    for (version, _) in WALKED {
        for ((row, unlike), mut steps) in ROWS.iter().zip(ways(&app, version)) {
            let png = dir.join("host.png");
            steps.extend(["observe".to_owned(), format!("screenshot {}", png.display())]);
            let (ok, v) = host_app(&app, version, &steps, &[]);
            let at = format!("iOS {version}, {row}");
            if !ok || v["status"] != "done" || v["sandboxed"] != true {
                wrong.push(format!("{at}: {} {}", v["status"], v["error"]));
                continue;
            }
            let host = elements(v["steps"][steps.len() - 2]["elements"].as_array().expect("elements"));
            println!("{at}: {} elements, started in {} ms, {} ms in all", host.len(), v["start_ms"], v["duration_ms"]);
            if host.is_empty() {
                wrong.push(format!("{at}: no elements"));
            }
            let Some(udid) = sim(version) else { continue };
            let theirs = dir.join("sim.png");
            let there = elements(&simulated(udid, row, &theirs));
            let (more, less) = (missing(&host, &there), missing(&there, &host));
            let (mean, far) = difference(&png, &theirs);
            println!("    {} more, {} less, pictures differ by {mean:.3}, {:.3}% far", more.len(), less.len(), far * 100.0);
            for e in more.iter().take(6) {
                println!("    + {e:?}");
            }
            for e in less.iter().take(6) {
                println!("    - {e:?}");
            }
            // 26.5's light glass buttons are a shade off (docs/research/ios-host-app.md).
            if unlike.is_empty() && (!more.is_empty() || !less.is_empty() || mean > 2.0 || far > 0.01) {
                wrong.push(format!("{at}: isn't the simulator's screen"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs what the walk needs"]
fn text_is_typed_and_several_run_at_once() {
    let Some(app) = app() else { return };
    let (version, _) = WALKED[0];
    let way = ways(&app, version).swap_remove(ROWS.iter().position(|(r, _)| *r == "Forms & Input").expect("a row"));
    let pids: Vec<u64> = std::thread::scope(|s| {
        let runs: Vec<_> = ["Ada", "Grace", "Edsger"]
            .map(|name| {
                let (app, mut steps) = (&app, way.clone());
                s.spawn(move || {
                    steps.extend(["tap Name".to_owned(), format!("text {name}")]);
                    let (ok, v) = host_app(app, version, &steps, &[]);
                    assert!(ok, "{v:#}");
                    let texts = v["steps"][steps.len() - 1]["texts"].as_array().expect("texts").clone();
                    assert!(texts.iter().any(|t| t.as_str() == Some(name)), "{name:?} isn't in {texts:?}");
                    v["pid"].as_u64().expect("a pid")
                })
            })
            .into_iter()
            .collect();
        runs.into_iter().map(|r| r.join().expect("a run")).collect()
    });
    assert!(pids[0] != pids[1] && pids[1] != pids[2] && pids[0] != pids[2], "{pids:?}");
    for pid in pids {
        let left = Command::new("/bin/ps").args(["-p", &pid.to_string(), "-o", "command="]).output().expect("ps");
        assert!(!String::from_utf8_lossy(&left.stdout).contains("Playground"), "{pid} is still there");
    }
}

/// An app that says of each thing outside its folder whether it could do it, and what each address in its Info.plist answered.
const TRIES: &str = r#"
#import <UIKit/UIKit.h>
#import <dlfcn.h>
#import <fcntl.h>
#import <netdb.h>
#import <signal.h>
#import <spawn.h>
#import <unistd.h>
static UILabel *label;
static void say(NSString *line) {
  dispatch_async(dispatch_get_main_queue(), ^{ label.text = [label.text stringByAppendingFormat:@"%@\n", line]; });
}
static void could(NSString *what, BOOL yes) { say([NSString stringWithFormat:@"%@: %s", what, yes ? "yes" : strerror(errno)]); }
@interface Scene : UIResponder <UIWindowSceneDelegate>
@property(nonatomic) UIWindow *window;
@end
@implementation Scene
- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
  self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
  UIViewController *c = [UIViewController new];
  c.view.backgroundColor = UIColor.whiteColor;
  label = [[UILabel alloc] initWithFrame:CGRectMake(20, 100, 360, 600)];
  label.numberOfLines = 0;
  label.text = @"";
  [c.view addSubview:label];
  self.window.rootViewController = c;
  [self.window makeKeyAndVisible];
  NSDictionary *info = NSBundle.mainBundle.infoDictionary;
  could(@"read", open([info[@"Secret"] fileSystemRepresentation], O_RDONLY) >= 0);
  could(@"write", open([info[@"Outside"] fileSystemRepresentation], O_WRONLY | O_CREAT, 0600) >= 0);
  could(@"home", [@"x" writeToFile:[NSHomeDirectory() stringByAppendingPathComponent:@"Documents/x"] atomically:YES encoding:4 error:nil]);
  pid_t p;
  char *args[] = {"/usr/bin/true", 0}, *none[] = {0};
  errno = posix_spawn(&p, args[0], 0, 0, args, none);
  could(@"start", !errno);
  could(@"signal", !kill(getppid(), 0));
  struct addrinfo *found = NULL;
  int gai = getaddrinfo([info[@"Mac"] UTF8String], "80", NULL, &found);
  say([NSString stringWithFormat:@"name: %s", gai ? gai_strerror(gai) : "yes"]);
  for (NSString *url in info[@"Urls"])
    [[NSURLSession.sharedSession dataTaskWithURL:[NSURL URLWithString:url]
                               completionHandler:^(NSData *data, NSURLResponse *r, NSError *e) {
                                 say([NSString stringWithFormat:@"%@ %@", [NSURL URLWithString:url].scheme,
                                                                e ? [NSString stringWithFormat:@"failed %ld", (long)e.code]
                                                                  : [NSString stringWithFormat:@"answered %ld", (long)[(id)r statusCode]]]);
                               }] resume];
}
@end
@interface App : UIResponder <UIApplicationDelegate>
@end
@implementation App
- (UISceneConfiguration *)application:(UIApplication *)a configurationForConnectingSceneSession:(UISceneSession *)s options:(UISceneConnectionOptions *)o {
  UISceneConfiguration *c = [[UISceneConfiguration alloc] initWithName:nil sessionRole:s.role];
  c.delegateClass = Scene.class;
  return c;
}
@end
int main(int argc, char **argv) { @autoreleasepool { return UIApplicationMain(argc, argv, nil, @"App"); } }
"#;

/// [`TRIES`] as an app in `dir`.
fn tries(dir: &Path, urls: &[String]) -> String {
    let app = dir.join("Tries.app");
    std::fs::create_dir_all(&app).expect("a bundle");
    std::fs::write(dir.join("tries.m"), TRIES).expect("source");
    std::fs::write(dir.join("secret"), "x").expect("a file outside");
    let urls: String = urls.iter().map(|u| format!("<string>{u}</string>")).collect();
    // This Mac's own Bonjour name, which /etc/hosts hasn't got: only mDNSResponder answers it.
    let name = Command::new("/usr/sbin/scutil").args(["--get", "LocalHostName"]).output().expect("scutil");
    let mac = format!("{}.local", String::from_utf8_lossy(&name.stdout).trim());
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>dev.simee.tries</string>
<key>CFBundleExecutable</key><string>Tries</string><key>CFBundlePackageType</key><string>APPL</string><key>UILaunchScreen</key><dict/>
<key>UIApplicationSceneManifest</key><dict><key>UIApplicationSupportsMultipleScenes</key><false/></dict>
<key>NSAppTransportSecurity</key><dict><key>NSAllowsArbitraryLoads</key><true/></dict>
<key>Secret</key><string>{0}/secret</string><key>Outside</key><string>{0}/outside</string><key>Mac</key><string>{mac}</string><key>Urls</key><array>{urls}</array></dict></plist>"#,
        dir.display()
    );
    std::fs::write(app.join("Info.plist"), info).expect("its plist");
    compile(&app, &dir.join("tries.m"), "Tries", &["UIKit", "Foundation"]);
    app.to_string_lossy().into_owned()
}

fn compile(app: &Path, source: &Path, name: &str, frameworks: &[&str]) {
    let out = sim_apple_tooling::xcode_host::xcrun()
        .args(["--sdk", "iphonesimulator", "clang", "-target", "arm64-apple-ios18.0-simulator", "-fobjc-arc"])
        .args(frameworks.iter().flat_map(|f| ["-framework", f]))
        .arg("-o")
        .arg(app.join(name))
        .arg(source)
        .output()
        .expect("clang");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let signed = Command::new("/usr/bin/codesign").args(["-fs", "-"]).arg(app).output().expect("codesign");
    assert!(signed.status.success(), "{}", String::from_utf8_lossy(&signed.stderr));
}

/// `source` as the app `NAME.app` in `dir`, `dev.simee.name`, with `keys` in its plist and App Transport Security on.
fn build(dir: &Path, name: &str, source: &str, keys: &str, frameworks: &[&str]) -> String {
    let app = dir.join(format!("{name}.app"));
    std::fs::create_dir_all(&app).expect("a bundle");
    std::fs::write(dir.join("source.m"), source).expect("source");
    let info = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>dev.simee.{}</string>
<key>CFBundleExecutable</key><string>{name}</string><key>CFBundlePackageType</key><string>APPL</string><key>UILaunchScreen</key><dict/>
<key>UIApplicationSceneManifest</key><dict><key>UIApplicationSupportsMultipleScenes</key><false/></dict>{keys}</dict></plist>"#,
        name.to_lowercase()
    );
    std::fs::write(app.join("Info.plist"), info).expect("its plist");
    compile(&app, &dir.join("source.m"), name, frameworks);
    app.to_string_lossy().into_owned()
}

/// A server on 127.0.0.1 that answers every request with 204.
fn server() -> String {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let url = format!("http://{}/", listener.local_addr().expect("its address"));
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.read(&mut [0; 4096]);
            let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
        }
    });
    url
}

/// `openssl` serving HTTPS on 127.0.0.1 with a certificate that signs itself, until it is dropped.
struct SelfSigned {
    url: String,
    server: std::process::Child,
    _dir: sim_core::scratch::Scratch,
}

impl Drop for SelfSigned {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

fn self_signed() -> SelfSigned {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-tls");
    let made = std::process::Command::new("/usr/bin/openssl")
        .current_dir(&dir)
        .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=127.0.0.1"])
        .args(["-keyout", "key.pem", "-out", "cert.pem"])
        .output()
        .expect("openssl");
    assert!(made.status.success(), "{made:?}");
    let port = std::net::TcpListener::bind("127.0.0.1:0").expect("a port").local_addr().expect("its address").port();
    let server = std::process::Command::new("/usr/bin/openssl")
        .current_dir(&dir)
        .args(["s_server", "-www", "-key", "key.pem", "-cert", "cert.pem", "-accept", &port.to_string()])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("openssl s_server");
    SelfSigned { url: format!("https://127.0.0.1:{port}/"), server, _dir: dir }
}

/// The sandbox around an app on the real runtime: what `crates/sim-hostapp`'s tests see of the launcher, from UIKit.
#[test]
#[ignore = "needs an Apple silicon Mac with Xcode and an iOS runtime that host_app takes"]
fn an_app_reaches_nothing_outside_its_folder() {
    let untrusted = self_signed();
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-tries");
    let root = std::fs::canonicalize(&dir).expect("a real path");
    let mut urls = vec![server(), untrusted.url.clone()];
    // An https server with a good certificate, such as https://example.com/: not asked for unless named.
    urls.extend(std::env::var("SIMEE_E2E_HOST_APP_IOS_URL"));
    let app = tries(&root, &urls);
    for (version, _) in WALKED {
        for network in [false, true] {
            let steps = ["observe", "swipe 600,2000 600,1900 1500", "observe"].map(str::to_owned);
            let (ok, v) = host_app(&app, version, &steps, if network { &["--network"] } else { &[] });
            assert!(ok, "{v:#}");
            let said = v["steps"][2]["texts"][0].as_str().unwrap_or_default().to_owned();
            println!("iOS {version}, network {network}:\n{said}");
            for what in ["read", "write", "start", "signal"] {
                assert!(said.contains(&format!("{what}: Operation not permitted")), "iOS {version}: {said}");
            }
            assert!(said.contains("home: yes"), "{said}");
            assert_eq!(said.contains("http answered 204"), network, "iOS {version}: {said}");
            assert_eq!(said.contains("name: yes"), network, "iOS {version}: {said}");
            // trustd refuses a certificate nobody signed, as on a simulator (-1202); with no network nothing is connected.
            assert_eq!(said.contains("https failed -1202"), network, "iOS {version}: {said}");
            // A server with a certificate that is good is answered, when one is named.
            if std::env::var_os("SIMEE_E2E_HOST_APP_IOS_URL").is_some() {
                assert_eq!(said.contains("https answered 200"), network, "iOS {version}: {said}");
            }
        }
    }
    assert!(!root.join("outside").exists());
}

/// `--no-sandbox` over the same app, against this test's own two servers only: it reaches what the sandbox keeps from it, and
/// certificates are still checked.
#[test]
#[ignore = "needs an Apple silicon Mac with Xcode and an iOS runtime that host_app takes"]
fn without_the_sandbox_an_app_is_you_and_certificates_are_still_checked() {
    let untrusted = self_signed();
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-open");
    let root = std::fs::canonicalize(&dir).expect("a real path");
    let app = tries(&root, &[server(), untrusted.url.clone()]);
    for (version, _) in WALKED {
        for network in [true, false] {
            let steps = ["observe", "swipe 600,2000 600,1900 1500", "observe"].map(str::to_owned);
            let flags: &[&str] = if network { &["--no-sandbox"] } else { &["--no-sandbox", "--no-network"] };
            let (ok, v) = host_app(&app, version, &steps, flags);
            assert!(ok, "{v:#}");
            assert_eq!((v["sandboxed"].as_bool(), v["network"].as_bool()), (Some(false), Some(network)), "{v:#}");
            let said = v["steps"][2]["texts"][0].as_str().unwrap_or_default();
            for what in ["read", "write", "start"] {
                assert!(said.contains(&format!("{what}: yes")), "iOS {version}: {said}");
            }
            assert_eq!(said.contains("http answered 204"), network, "iOS {version}: {said}");
            assert_eq!(said.contains("name: yes"), network, "iOS {version}: {said}");
            assert_eq!(said.contains("https failed -1202"), network, "iOS {version}: {said}");
            let _ = std::fs::remove_file(root.join("outside"));
        }
    }
}

/// A DNS server on 127.0.0.1 that says `name` is 127.0.0.1 and knows no other name.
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
                a.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 127, 0, 0, 1]);
            }
            let _ = socket.send_to(&a, from);
        }
    });
    at
}

/// A run's own names: `URLSession` and `getaddrinfo` reach this test's server by a name `dns.hosts` gives and by one only
/// `dns.servers` knows.
#[test]
#[ignore = "needs an Apple silicon Mac with Xcode and an iOS runtime that host_app takes"]
fn a_runs_own_names_are_answered() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-dns");
    let root = std::fs::canonicalize(&dir).expect("a real path");
    let port = server().trim_end_matches('/').rsplit(':').next().expect("a port").to_owned();
    let dns = json!({"hosts": {"api.simee.invalid": "127.0.0.1"}, "servers": [name_server("other.simee.invalid")]}).to_string();
    for (name, told) in [("api.simee.invalid", true), ("other.simee.invalid", true), ("none.simee.invalid", false)] {
        let app = tries(&root, &[format!("http://{name}:{port}/")]);
        for (version, _) in WALKED {
            let steps = ["observe", "swipe 600,2000 600,1900 1500", "observe"].map(str::to_owned);
            let (ok, v) = host_app(&app, version, &steps, &["--network", "--dns", &dns]);
            assert!(ok, "{v:#}");
            let said = v["steps"][2]["texts"][0].as_str().unwrap_or_default();
            assert_eq!(said.contains("http answered 204"), told, "iOS {version} {name}: {said}");
        }
    }
}

/// An app that says what it is told of the network and how its connections end, a line each, in order.
const NETWORK: &str = r#"
#import <Network/Network.h>
#import <SystemConfiguration/SystemConfiguration.h>
#import <UIKit/UIKit.h>
#import <arpa/inet.h>
#import <netinet/in.h>
#import <sys/socket.h>
#import <unistd.h>
static struct sockaddr_in local(int port) {
  struct sockaddr_in a = {.sin_family = AF_INET, .sin_len = sizeof a, .sin_port = htons(port), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
  return a;
}
static NSString *fetch(NSString *url) {
  NSURLSessionConfiguration *c = NSURLSessionConfiguration.ephemeralSessionConfiguration;
  c.waitsForConnectivity = [url hasSuffix:@"/waits"];
  c.timeoutIntervalForResource = 10;
  __block NSString *said = nil;
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  [[[NSURLSession sessionWithConfiguration:c] dataTaskWithURL:[NSURL URLWithString:url]
                                            completionHandler:^(NSData *d, NSURLResponse *r, NSError *e) {
                                              said = e ? [NSString stringWithFormat:@"failed %ld", (long)e.code]
                                                       : [NSString stringWithFormat:@"answered %ld", (long)[(id)r statusCode]];
                                              dispatch_semaphore_signal(done);
                                            }] resume];
  dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
  return said;
}
static NSString *connected(int port, BOOL udp) {
  nw_parameters_t p = udp ? nw_parameters_create_secure_udp(NW_PARAMETERS_DISABLE_PROTOCOL, NW_PARAMETERS_DEFAULT_CONFIGURATION)
                          : nw_parameters_create_secure_tcp(NW_PARAMETERS_DISABLE_PROTOCOL, NW_PARAMETERS_DEFAULT_CONFIGURATION);
  char text[8];
  snprintf(text, sizeof text, "%d", port);
  nw_connection_t c = nw_connection_create(nw_endpoint_create_host("127.0.0.1", text), p);
  __block NSString *said = @"nothing";
  __block BOOL over = NO;
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  void (^end)(NSString *) = ^(NSString *what) {
    if (!over) { over = YES; said = what; dispatch_semaphore_signal(done); }
  };
  dispatch_queue_t q = dispatch_queue_create("c", NULL);
  nw_connection_set_queue(c, q);
  nw_connection_set_state_changed_handler(c, ^(nw_connection_state_t state, nw_error_t e) {
    if (e) end([NSString stringWithFormat:@"error %d", nw_error_get_error_code(e)]);
    else if (state == nw_connection_state_ready && !udp) end(@"ready");
    else if (state == nw_connection_state_ready) {
      nw_connection_send(c, dispatch_data_create("ping", 4, q, DISPATCH_DATA_DESTRUCTOR_DEFAULT), NW_CONNECTION_DEFAULT_MESSAGE_CONTEXT,
                         true, ^(nw_error_t sent) {});
      nw_connection_receive_message(c, ^(dispatch_data_t d, nw_content_context_t x, bool whole, nw_error_t got) {
        end([NSString stringWithFormat:@"got %zu", d ? dispatch_data_get_size(d) : 0]);
      });
    }
  });
  nw_connection_start(c);
  dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC));
  nw_connection_cancel(c);
  return said;
}
static NSString *told(void) {
  NSMutableString *all = [NSMutableString string];
  nw_path_monitor_t m = nw_path_monitor_create();
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  __block nw_path_t path = nil;
  nw_path_monitor_set_queue(m, dispatch_queue_create("p", NULL));
  nw_path_monitor_set_update_handler(m, ^(nw_path_t now) {
    if (!path) { path = now; dispatch_semaphore_signal(done); }
  });
  nw_path_monitor_start(m);
  dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
  [all appendFormat:@"path %d wifi %d wired %d cellular %d expensive %d constrained %d\n", nw_path_get_status(path),
                    nw_path_uses_interface_type(path, nw_interface_type_wifi), nw_path_uses_interface_type(path, nw_interface_type_wired),
                    nw_path_uses_interface_type(path, nw_interface_type_cellular), nw_path_is_expensive(path), nw_path_is_constrained(path)];
  struct sockaddr_in zero = {.sin_family = AF_INET, .sin_len = sizeof zero};
  SCNetworkReachabilityFlags flags = 0;
  SCNetworkReachabilityGetFlags(SCNetworkReachabilityCreateWithAddress(NULL, (void *)&zero), &flags);
  [all appendFormat:@"reachability 0x%x\n", flags];
  NSDictionary *info = NSBundle.mainBundle.infoDictionary;
  int tcp = [info[@"Tcp"] intValue], udp = [info[@"Udp"] intValue], closed = [info[@"Closed"] intValue];
  [all appendFormat:@"waits %@\n", fetch([NSString stringWithFormat:@"http://127.0.0.1:%d/waits", tcp])];
  [all appendFormat:@"refused URLSession %@\n", fetch([NSString stringWithFormat:@"http://127.0.0.1:%d/", closed])];
  [all appendFormat:@"refused NWConnection %@\n", connected(closed, NO)];
  struct sockaddr_in to = local(closed);
  int s = socket(AF_INET, SOCK_STREAM, 0);
  int r = connect(s, (void *)&to, sizeof to);
  [all appendFormat:@"refused socket %d\n", r ? errno : 0];
  close(s);
  to = local(udp);
  s = socket(AF_INET, SOCK_DGRAM, 0);
  struct timeval wait = {.tv_sec = 5};
  setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof wait);
  char answer[16];
  sendto(s, "ping", 4, 0, (void *)&to, sizeof to);
  [all appendFormat:@"udp socket got %zd\n", recv(s, answer, sizeof answer, 0)];
  close(s);
  [all appendFormat:@"udp NWConnection %@\n", connected(udp, YES)];
  [all appendFormat:@"tcp NWConnection %@\n", connected(tcp, NO)];
  // App Transport Security stops this before anything is sent.
  [all appendFormat:@"plain HTTP by name %@\n", fetch(@"http://example.com/")];
  return all;
}
@interface Scene : UIResponder <UIWindowSceneDelegate>
@property(nonatomic) UIWindow *window;
@end
@implementation Scene
- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
  self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
  UIViewController *c = [UIViewController new];
  c.view.backgroundColor = UIColor.whiteColor;
  UILabel *label = [[UILabel alloc] initWithFrame:CGRectMake(20, 100, 360, 600)];
  label.numberOfLines = 0;
  label.text = @"";
  [c.view addSubview:label];
  self.window.rootViewController = c;
  [self.window makeKeyAndVisible];
  dispatch_async(dispatch_get_global_queue(0, 0), ^{
    NSString *said = told();
    dispatch_async(dispatch_get_main_queue(), ^{ label.text = said; });
  });
}
@end
@interface App : UIResponder <UIApplicationDelegate>
@end
@implementation App
- (UISceneConfiguration *)application:(UIApplication *)a configurationForConnectingSceneSession:(UISceneSession *)s options:(UISceneConnectionOptions *)o {
  UISceneConfiguration *c = [[UISceneConfiguration alloc] initWithName:nil sessionRole:s.role];
  c.delegateClass = Scene.class;
  return c;
}
@end
int main(int argc, char **argv) { @autoreleasepool { return UIApplicationMain(argc, argv, nil, @"App"); } }
"#;

/// A UDP socket on 127.0.0.1 that sends each datagram back.
fn echo() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("a port");
    let port = socket.local_addr().expect("bound").port();
    std::thread::spawn(move || {
        let mut q = [0; 512];
        while let Ok((n, from)) = socket.recv_from(&mut q) {
            let _ = socket.send_to(&q[..n], from);
        }
    });
    port
}

/// The path, reachability, refused connections, datagrams and App Transport Security are what a booted simulator on this Mac
/// says of them, with `--network` and with `--no-sandbox`.
#[test]
#[ignore = "needs an Apple silicon Mac with Xcode, an iOS runtime that host_app takes and a booted simulator of it in SIMEE_E2E_HOST_APP_IOS_SIMS"]
fn a_simulator_is_told_the_same_of_the_network() {
    let sims = std::env::var("SIMEE_E2E_HOST_APP_IOS_SIMS").unwrap_or_default();
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-network");
    let root = std::fs::canonicalize(&dir).expect("a real path");
    let tcp: u16 = server().trim_end_matches('/').rsplit(':').next().expect("a port").parse().expect("a number");
    // Bound and let go: nothing listens there.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a port").local_addr().expect("its address").port();
    let keys = format!(
        "<key>Tcp</key><integer>{tcp}</integer><key>Udp</key><integer>{}</integer><key>Closed</key><integer>{closed}</integer>",
        echo()
    );
    let app = build(&root, "Network", NETWORK, &keys, &["UIKit", "Foundation", "Network", "SystemConfiguration"]);
    let said = |elements: &[Value]| {
        elements.iter().find_map(|e| e["label"].as_str().filter(|t| t.contains("plain HTTP")).map(|t| t.trim().to_owned()))
    };
    let mut compared = 0;
    for (version, _) in WALKED {
        let Some(udid) = sims.split(',').find_map(|s| s.split_once('=').filter(|(v, _)| v == version).map(|(_, udid)| udid)) else {
            continue;
        };
        call("install", &json!({"device": udid, "path": app}));
        call("launch", &json!({"device": udid, "bundle_id": "dev.simee.network", "restart": true}));
        let simulator = (0..60)
            .find_map(|_| {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let v = call("observe", &json!({"device": udid}));
                let mut all = Vec::new();
                v["windows"].as_array().into_iter().flatten().for_each(|w| flat(&w["root"], &mut all));
                said(&all)
            })
            .expect("the simulator's app says it");
        println!("iOS {version}, the simulator:\n{simulator}");
        for flags in [["--network"], ["--no-sandbox"]] {
            let steps = ["observe", "swipe 600,2000 600,1900 8000", "observe"].map(str::to_owned);
            let (ok, v) = host_app(&app, version, &steps, &flags);
            assert!(ok, "{v:#}");
            let here = v["steps"][2]["texts"].as_array().into_iter().flatten().filter_map(Value::as_str);
            let here = here.map(str::trim).find(|t| t.contains("plain HTTP")).unwrap_or_default();
            assert_eq!(here, simulator, "iOS {version}, {flags:?}");
            assert_eq!(
                v["stood_in"]
                    .as_array()
                    .map_or(0, |s| s.iter().filter(|s| s["name"].as_str().is_some_and(|n| n.contains("network"))).count()),
                0,
                "{v:#}"
            );
        }
        compared += 1;
    }
    assert!(compared > 0, "no simulator of a walked runtime in SIMEE_E2E_HOST_APP_IOS_SIMS");
}

/// Three bands of known colors, and a dot over the last that keeps moving.
const BANDS: &str = r#"
#import <UIKit/UIKit.h>
@interface Scene : UIResponder <UIWindowSceneDelegate>
@property(nonatomic) UIWindow *window;
@end
@implementation Scene
- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options {
  self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
  UIViewController *c = [UIViewController new];
  CGSize size = self.window.bounds.size;
  CGFloat of[3][3] = {{200, 30, 40}, {30, 160, 60}, {40, 70, 210}};
  for (int i = 0; i < 3; i++) {
    UIView *band = [[UIView alloc] initWithFrame:CGRectMake(0, size.height * i / 3, size.width, size.height / 3 + 1)];
    band.backgroundColor = [UIColor colorWithRed:of[i][0] / 255 green:of[i][1] / 255 blue:of[i][2] / 255 alpha:1];
    [c.view addSubview:band];
  }
  UIView *dot = [[UIView alloc] initWithFrame:CGRectMake(20, size.height - 80, 40, 40)];
  dot.backgroundColor = UIColor.whiteColor;
  [c.view addSubview:dot];
  self.window.rootViewController = c;
  [self.window makeKeyAndVisible];
  [UIView animateWithDuration:1 delay:0 options:UIViewAnimationOptionRepeat | UIViewAnimationOptionAutoreverse
                   animations:^{ dot.transform = CGAffineTransformMakeTranslation(size.width - 80, 0); } completion:nil];
}
@end
@interface App : UIResponder <UIApplicationDelegate>
@end
@implementation App
- (UISceneConfiguration *)application:(UIApplication *)a configurationForConnectingSceneSession:(UISceneSession *)s options:(UISceneConnectionOptions *)o {
  UISceneConfiguration *c = [[UISceneConfiguration alloc] initWithName:nil sessionRole:s.role];
  c.delegateClass = Scene.class;
  return c;
}
@end
int main(int argc, char **argv) { @autoreleasepool { return UIApplicationMain(argc, argv, nil, @"App"); } }
"#;

/// A recorded run (#6477): no CPU copies a picture on its way to the encoder, and the colors come out of the video as they went in.
#[test]
#[ignore = "needs an Apple silicon Mac with Xcode and an iOS runtime that host_app takes"]
fn a_recorded_run_keeps_its_colors_and_copies_nothing() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-record");
    let root = std::fs::canonicalize(&dir).expect("a real path");
    let app = build(&root, "Bands", BANDS, "", &["UIKit", "Foundation", "CoreGraphics"]);
    let kept = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_simee")).args(args).env("SIMEE_PERF_DIR", &root).output().expect("simee runs");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let version = WALKED[0].0;
    {
        let (ok, text, why) =
            kept(&["host-app", &app, "--runtime", version, "--json", "--record", "--step", "swipe 600,1000 600,990 3000"]);
        assert!(ok, "{text}{why}");
        let v: Value = serde_json::from_str(&text).expect("an answer");
        assert!(v["frames"]["drawn"].as_u64() > Some(30), "the dot moves: {v:#}");
        assert_eq!(v["frames"]["cpu_copies"], 0, "{v:#}");
        let id = v["recording"]["id"].as_str().unwrap_or_else(|| panic!("{v:#}"));
        let png = root.join("frame.png");
        let (ok, _, why) = kept(&["recording", "frame", id, "9000000000000000", "--out", png.to_str().expect("a path")]);
        if why.contains("unsupported") {
            return eprintln!("colors not looked at: {}", why.trim());
        }
        assert!(ok, "{why}");
        let picture = decode_png(&std::fs::read(&png).expect("a picture")).expect("a PNG");
        let (w, h) = (picture.width as usize, picture.height as usize);
        for (band, color) in [[200u8, 30, 40], [30, 160, 60], [40, 70, 210]].iter().enumerate() {
            let at = (h * (2 * band + 1) / 6 * w + w / 2) * 4;
            let got = &picture.rgba[at..at + 3];
            assert!(got.iter().zip(color).all(|(a, b)| a.abs_diff(*b) <= 6), "iOS {version}, band {band}: {got:?} for {color:?}");
        }
    }
}

/// A simee that is killed in the middle of a run: its processes end by themselves, and the next run removes its folder.
#[test]
#[ignore = "needs an Apple silicon Mac with Xcode and an iOS runtime that host_app takes"]
fn a_killed_simee_leaves_nothing_after_the_next_run() {
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-ios-killed");
    let root = std::fs::canonicalize(&dir).expect("a real path");
    let app = tries(&root, &[]);
    let tmp = root.join("tmp");
    std::fs::create_dir(&tmp).expect("a folder");
    let run = |step: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_simee"));
        c.args(["host-app", &app, "--runtime", WALKED[0].0, "--json", "--step", step])
            .env("TMPDIR", &tmp)
            .stdout(std::process::Stdio::null());
        c.spawn().expect("simee")
    };
    let folders = || std::fs::read_dir(&tmp).expect("the folder").flatten().map(|e| e.path()).collect::<Vec<_>>();
    let mut killed = run("swipe 600,2000 600,1900 10000");
    let started = || {
        let results = folders().into_iter().find_map(|f| std::fs::read_to_string(f.join("run/results.jsonl")).ok())?;
        serde_json::from_str::<Value>(results.lines().next()?).ok()?["pid"].as_u64()
    };
    let pid = (0..600).find_map(|_| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        started()
    });
    killed.kill().expect("killed");
    killed.wait().expect("reaped");
    let pid = pid.expect("the app started").to_string();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let left = Command::new("/bin/ps").args(["-p", &pid, "-o", "command="]).output().expect("ps");
    assert!(!String::from_utf8_lossy(&left.stdout).contains("Tries"), "the app is still there");
    assert!(!folders().is_empty(), "nobody was there to remove it");
    assert!(run("observe").wait().expect("a run").success());
    assert_eq!(folders(), Vec::<std::path::PathBuf>::new());
}
