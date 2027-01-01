use std::path::Path;

use super::*;

fn runtime(version: &str, build: &str) -> Runtime {
    let json = json!({"x": {"identifier": "x", "runtimeIdentifier": format!("com.apple.CoreSimulator.SimRuntime.iOS-{}", version.replace('.', "-")),
        "platformIdentifier": "com.apple.platform.iphonesimulator", "version": version, "build": build, "state": "Ready"}});
    sim_core::apple_runtime::parse_runtimes(&json.to_string()).expect("a list").remove(0)
}

#[test]
fn a_run_takes_the_newest_walked_version() {
    let all = [runtime("26.5", "23F77"), runtime("27.2", "24B8117"), runtime("27.4", "24E1")];
    let chosen = |w, f| choose(&all, w, f).map(|r| r.version.clone());
    assert_eq!(chosen(None, false).as_deref(), Ok("27.2"));
    assert_eq!(chosen(Some("26.5"), false).as_deref(), Ok("26.5"));
    assert_eq!(chosen(Some("iOS 26.5"), false).as_deref(), Ok("26.5"));
    assert_eq!(chosen(Some("24B8117"), false).as_deref(), Ok("27.2"));
}

#[test]
fn a_version_nobody_walked_is_refused_unless_forced() {
    let all = [runtime("27.4", "24E1")];
    let e = choose(&all, Some("27.4"), false).expect_err("not walked");
    assert!(e.contains("27.2 (24B8117) and 26.5 (23F77)") && e.contains("force"), "{e}");
    assert_eq!(choose(&all, Some("27.4"), true).map(|r| r.build.as_str()), Ok("24E1"));
    assert!(choose(&all, None, false).expect_err("none walked").contains("none of these is installed"));
    assert_eq!(choose(&all, None, true).map(|r| r.build.as_str()), Ok("24E1"));
    // Another build of a walked version is another iOS: a beta's screens differ.
    assert!(choose(&[runtime("27.2", "24B1")], None, false).is_err());
    assert!(choose(&all, Some("18.0"), true).expect_err("not there").contains("iOS 18.0 isn't installed"));
}

#[test]
fn an_unready_runtime_is_not_there() {
    let mut r = runtime("27.2", "24B8117");
    r.state = "Unusable".into();
    assert!(choose(&[r], None, true).is_err());
}

#[test]
fn a_bundle_says_its_program_and_the_least_ios() {
    let mut info = json!({"CFBundleIdentifier": "a.b", "CFBundleExecutable": "App", "MinimumOSVersion": "26.0"});
    assert_eq!(bundle(&info, "26.5"), Ok(Bundle { id: "a.b".into(), executable: "App".into() }));
    info["MinimumOSVersion"] = json!("27.0");
    assert!(bundle(&info, "26.5").expect_err("too old").contains("needs iOS 27.0"));
    info["CFBundleExecutable"] = json!("../../bin/sh");
    assert!(bundle(&info, "27.2").is_err());
    assert!(bundle(&json!({"CFBundleExecutable": "App"}), "27.2").is_err());
}

/// The headers of a 64-bit Mach-O program for `platform`, after one other load command.
fn program(cpu: u32, platform: u32) -> Vec<u8> {
    let words: [u32; 18] = [0xfeed_facf, cpu, 0, 2, 2, 40, 0, 0, 0x1b, 16, 0, 0, LC_BUILD_VERSION, 24, platform, 0, 0, 0];
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn fat(slices: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut head: Vec<u8> = [0xcafe_babe_u32, slices.len() as u32].iter().flat_map(|w| w.to_be_bytes()).collect();
    let mut body: Vec<u8> = Vec::new();
    for (cpu, bytes) in slices {
        let offset = 256 + body.len() as u32;
        head.extend([*cpu, 0, offset, bytes.len() as u32, 0].iter().flat_map(|w| w.to_be_bytes()));
        body.extend(bytes);
    }
    head.resize(256, 0);
    head.extend(body);
    head
}

#[test]
fn only_a_simulator_build_for_apple_silicon_runs() {
    assert_eq!(built_for_simulator(&program(ARM64, IOS_SIMULATOR)), Ok(()));
    assert!(built_for_simulator(&program(ARM64, IOS)).expect_err("a phone's").contains("built for a device"));
    assert!(built_for_simulator(&program(ARM64, 1)).expect_err("a Mac's").contains("another platform"));
    let intel = 0x0100_0007;
    assert!(built_for_simulator(&program(intel, IOS_SIMULATOR)).expect_err("Intel").contains("Apple silicon"));
    let both = fat(&[(intel, program(intel, IOS_SIMULATOR)), (ARM64, program(ARM64, IOS_SIMULATOR))]);
    assert_eq!(built_for_simulator(&both), Ok(()));
    assert!(built_for_simulator(&fat(&[(intel, program(intel, IOS_SIMULATOR))])).is_err());
}

#[test]
fn a_torn_or_odd_program_is_refused_and_ends() {
    let whole = fat(&[(ARM64, program(ARM64, IOS_SIMULATOR))]);
    for n in 0..whole.len() - 13 {
        assert!(built_for_simulator(&whole[..n]).is_err(), "{n} bytes");
    }
    // Load commands of no size don't loop.
    let mut zeros = program(ARM64, IOS);
    zeros[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    zeros[32..].fill(0);
    assert!(built_for_simulator(&zeros).is_err());
    let mut far = fat(&[(ARM64, Vec::new())]);
    far[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(built_for_simulator(&far).is_err());
}

fn paths() -> Paths<'static> {
    Paths {
        runtime: Path::new("/rt"),
        shared_cache: Path::new("/cache"),
        device_types: Path::new("/types"),
        app: Path::new("/a \"b\"/X.app"),
        program: Path::new("/a \"b\"/X.app/X"),
        library: Path::new("/n/app.dylib"),
        compiler_library: Path::new("/n/compiler.dylib"),
        trust_library: Path::new("/n/trustd.dylib"),
        trust_home: Path::new("/w/trustd"),
        run: Path::new("/w/run"),
        compiler_tmp: Path::new("/w/compiler"),
        shader_cache: Path::new("/s"),
    }
}

#[test]
fn every_process_is_confined_to_its_own_folder() {
    let p = profiles(&paths(), false).expect("profiles");
    for text in [&p.app, &p.compiler, &p.gpu] {
        assert!(text.contains("(deny default)") && text.contains("(deny network*)"), "{text}");
        assert!(!text.contains("(allow network"), "{text}");
        assert_eq!(text.matches("file-write*").count(), 2, "/dev/null and its own folder: {text}");
    }
    assert!(p.app.contains(r#"(allow process-exec (literal "/a \"b\"/X.app/X"))"#), "{}", p.app);
    assert!(p.app.contains(r#"(allow file-read* file-write* (subpath "/w/run"))"#));
    assert!(p.compiler.contains(r#"(allow file-read* file-write* (subpath "/w/compiler"))"#));
    assert!(p.gpu.contains(r#"(allow file-read* file-write* (subpath "/s"))"#));
    assert!(!p.gpu.contains("process-exec"), "the GPU service starts nothing");
}

#[test]
fn the_network_is_for_the_app_alone() {
    let p = profiles(&paths(), true).expect("profiles");
    assert!(p.app.contains("(allow network*"));
    assert!(!p.compiler.contains("(allow network") && !p.gpu.contains("(allow network"));
}

#[test]
fn a_path_that_could_change_a_profile_is_refused() {
    let odd = Path::new("/a\n(allow default)");
    assert!(profiles(&Paths { app: odd, ..paths() }, false).is_err());
    let quoted = profiles(&Paths { app: Path::new("/a\")(allow default)(\""), ..paths() }, false).expect("quoted");
    assert!(quoted.app.contains(r#"(subpath "/a\")(allow default)(\"")"#), "{}", quoted.app);
}

#[test]
fn the_app_gets_only_its_own_environment() {
    let env = environment(&paths(), "27.2", "24B8117");
    let of = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(of("HOME"), Some("/w/run"));
    assert_eq!(of("TMPDIR"), Some("/w/run/tmp"));
    assert_eq!(of("DYLD_INSERT_LIBRARIES"), Some("/n/app.dylib"));
    assert_eq!((of("SIMULATOR_RUNTIME_VERSION"), of("SIMULATOR_MAINSCREEN_SCALE")), (Some("27.2"), Some("3.000000")));
}

#[test]
fn back_is_refused() {
    let steps = |l: &[&str]| crate::host_app::parse_steps(&l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).expect("steps");
    assert!(check_steps(&steps(&["observe", "back"])).expect_err("no back").contains("Android"));
    assert_eq!(check_steps(&steps(&["tap OK", "text a"])), Ok(()));
}

#[test]
fn the_launchers_word_is_read() {
    assert_eq!(end("exit 0\n"), Some(End::Exit(0)));
    assert_eq!(end("signal 6\n"), Some(End::Signal(6)));
    assert_eq!(end("unavailable init_with_xpc_connection\n"), Some(End::Unavailable("init_with_xpc_connection".into())));
    assert_eq!(end("unconfined the network could be used\n"), Some(End::Unconfined("the network could be used".into())));
    assert_eq!((end(""), end("exit\n"), end("exit x\n"), end("who knows\n")), (None, None, None, None));
}

const RESULTS: &str = r#"{"event":"started","pid":7,"bundle_id":"a.b","ms":5,"settled":true,"stood_in":[{"kind":"outside","name":"push: not available here"}]}
{"event":"step","ok":true,"ms":3,"settled":true,"texts":["Hi"],"stood_in":[]}
{"event":"step","ok":false,"ms":3,"settled":false,"error":"nothing on the screen says “x”","texts":["Hi"]}
{"event":"done"}
{"event":"st"#;

#[test]
fn a_run_ends_in_one_of_the_methods_words() {
    let steps = ["observe".to_owned(), "tap x".to_owned()];
    let (ok, zero) = (Ending::Completed, Some(End::Exit(0)));
    let mut r = parse(RESULTS);
    assert_eq!((r.started.as_ref().map(|s| (s.pid, s.stood_in.len())), r.done), (Some((7, 1)), true));
    assert_eq!(r.status(&ok, zero.as_ref(), 2), "step_failed");
    assert_eq!(r.error(&ok, zero.as_ref(), &steps).as_deref(), Some("step 2 (`tap x`): nothing on the screen says “x”"));
    r.steps[1].ok = true;
    assert_eq!((r.status(&ok, zero.as_ref(), 2), r.error(&ok, zero.as_ref(), &steps)), ("done", None));

    // The app called exit(0) itself after the first step: that isn't done.
    r.steps.pop();
    r.done = false;
    assert_eq!(r.status(&ok, zero.as_ref(), 2), "exit");
    assert_eq!(r.error(&ok, zero.as_ref(), &steps).as_deref(), Some("the app ended itself with code 0 in step 2 (`tap x`)"));
    let killed = Some(End::Signal(11));
    assert_eq!(r.error(&ok, killed.as_ref(), &steps).as_deref(), Some("the app was ended by signal 11 in step 2 (`tap x`)"));
    let late = Ending::TimedOut { secs: 5 };
    assert_eq!(r.error(&late, None, &steps).as_deref(), Some("the run hit its deadline in step 2 (`tap x`)"));

    r.threw = Some(("NSRangeException: beyond bounds".into(), String::new()));
    assert_eq!(r.status(&ok, killed.as_ref(), 2), "crashed");
    r.started = None;
    assert_eq!(r.status(&ok, killed.as_ref(), 2), "not_started");
    assert_eq!(
        r.error(&ok, killed.as_ref(), &steps).as_deref(),
        Some("the app threw while the app started: NSRangeException: beyond bounds")
    );
}

#[test]
fn a_missing_private_name_is_read() {
    assert_eq!(parse(r#"{"event":"unavailable","name":"-[CAContext x]"}"#).unavailable.as_deref(), Some("-[CAContext x]"));
}

#[test]
fn elements_read_as_a_simulators_do() {
    let tree = json!({"class": "UIApplication", "type": 1, "children": [{"class": "UIWindow", "type": 2, "frame": [0, 0, 402, 874], "children": [
        {"class": "UIButton", "type": 9, "traits": 1, "label": "Save", "identifier": "save", "frame": [10, 20, 100, 44]},
        {"class": "UITextField", "type": 50, "traits": 0, "value": "secret", "frame": [10, 80, 100, 44]}]}]});
    let all = elements(&tree, 7, "a.b").expect("elements");
    let save = all.iter().find(|n| n.node.label.as_deref() == Some("Save")).expect("the button");
    let b = save.node.bounds.expect("a box");
    assert_eq!((save.node.role, b.x, b.y, b.width, b.height), (Role::Button, 30, 60, 300, 132));
    assert_eq!(save.node.identifier.as_deref(), Some("save"));
    assert!(!json!(all).to_string().contains("secret"), "a password isn't told");
}
