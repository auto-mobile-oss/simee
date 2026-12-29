//! What a hostile app could try through the two processes that work for it: the shader compiler, which goes where a link in the app's
//! own folder leads, and the launcher, which the app asks for the compiler's port.

use std::collections::BTreeMap;

use sim_core::host_app_ios::{End, WALKED};
use sim_core::scratch::Scratch;

use super::*;
use crate::{native, runtime};

const PORT: &str = include_str!("hostile_tests/port.c");
const CACHE: &str = include_str!("hostile_tests/links.m");

fn clang(dir: &Path, sdk: &str, args: &[&str], name: &str, source: &str) -> PathBuf {
    let (from, to) = (dir.join(name), dir.join(name).with_extension(""));
    std::fs::write(&from, source).expect("source");
    let mut c = sim_apple_tooling::xcode_host::xcrun();
    let out = c.args(["--sdk", sdk, "clang", "-Wall", "-Werror"]).args(args).arg("-o").arg(&to).arg(&from).output().expect("clang");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    to
}

/// What `port.c`'s app said, and how the launcher said it ended. The launcher is the product's, with its sandbox.
fn at_the_port(dir: &Path, rounds: &str) -> (String, Option<End>) {
    let dir = std::fs::canonicalize(dir).expect("a real path");
    let xcode = native::xcode().expect("Xcode");
    let launcher = native::launcher_for_test(&dir.join("cache"), &xcode, &[]).expect("the launcher");
    let program = clang(&dir, "macosx", &[], "port.c", PORT);
    let library = clang(&dir, "macosx", &["-dynamiclib"], "nothing.c", "int nothing;\n");
    let (control, run) = (dir.join("control"), dir.join("run"));
    for d in [&control, &run] {
        std::fs::create_dir_all(d).expect("a folder");
    }
    let none = Path::new("/usr/lib");
    let paths = Paths {
        runtime: none,
        shared_cache: none,
        device_types: none,
        app: &program,
        program: &program,
        library: &library,
        compiler_library: &library,
        run: &run,
        compiler_tmp: &run,
        shader_cache: &run,
    };
    let p = pure::profiles(&paths, false).expect("profiles");
    // The shader compiler's allows its own program, which isn't this one.
    let own = |rule: &str| format!("({rule} (literal \"{}\"))\n", program.display());
    let compiler = [p.compiler, own("allow process-exec"), own("allow file-read*")].concat();
    for (name, text) in [("app.sb", p.app), ("compiler.sb", compiler), ("gpu.sb", p.gpu)] {
        std::fs::write(control.join(name), text).expect("a profile");
    }
    let mut c = Command::new(launcher);
    c.env_clear().current_dir(&run).arg(&control).arg(&program).arg(&library).args(["0", "A=b", "--"]).arg(&program).arg(rounds);
    let seen = launch::supervise(&mut c, Leftovers::Kill, Duration::from_secs(60), 64 << 10, &|_| {}, &|| false).expect("a run");
    let ended = std::fs::read_to_string(control.join("ended")).unwrap_or_default();
    (String::from_utf8_lossy(&seen.output).into_owned(), pure::end(&ended))
}

#[test]
fn an_app_gets_the_compilers_port_and_nothing_else_whatever_it_sends() {
    let dir = Scratch::new("hostapp-port");
    let (said, end) = at_the_port(&dir, "20000");
    let want = [
        "the answer is the compiler's port",
        "the same for every message id",
        "the same with load 0",
        "the same with load 1",
        "the same with load 2",
        "the same with load 3",
        "the same with load 4",
        "a lasting right gets no answer",
        "the launcher took every one of them",
        "the same after all that",
        "no answer had anything else in it",
    ];
    assert_eq!(said.lines().collect::<Vec<_>>(), want.map(|w| format!("{w}: yes")), "{end:?}");
    assert_eq!(end, Some(End::Exit(0)), "the launcher went on to the app's end");
}

/// The files under `dir`, with what is in them.
fn files_of(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for e in std::fs::read_dir(dir).expect("a folder").map(|e| e.expect("an entry").path()) {
        if e.is_dir() {
            all.extend(files_of(&e));
            all.insert(e, Vec::new());
        } else {
            // A lock that the compiler left is a link to nothing.
            all.insert(e.clone(), std::fs::read(&e).unwrap_or_default());
        }
    }
    all
}

/// Where the app leads the compiler, before a build and during builds: a folder of ours, and the cache of another app's run.
const PLACES: [&str; 4] = [
    "outside",
    "other/run/Library/Caches/c.d/com.apple.metalfe",
    "outside-during",
    "other-during/run/Library/Caches/c.d/com.apple.metalfe",
];

/// What the compiler did at each of [`PLACES`] on iOS `version`, under the launcher built with `flags`, and what the app said.
fn through_the_cache(dir: &Path, version: &str, flags: &[&str]) -> (Vec<String>, String) {
    let dir = std::fs::canonicalize(dir).expect("a real path");
    let xcode = native::xcode().expect("Xcode");
    let runtime = runtime::installed().expect("the runtimes").into_iter().find(|r| r.version == version).expect("an installed iOS");
    let files = runtime::files(&runtime, Path::new(runtime::MADE_CACHES), &runtime::macos_build().expect("its build")).expect("its files");
    let mut made = native::build(&dir.join("cache"), &xcode, &runtime.build, &|| false).expect("the native half");
    if !flags.is_empty() {
        made.launcher = native::launcher_for_test(&dir.join("open"), &xcode, flags).expect("the launcher");
    }

    let bundle = dir.join("X.app");
    std::fs::create_dir_all(&bundle).expect("a bundle");
    let target = ["-target", "arm64-apple-ios18.0-simulator", "-fobjc-arc", "-framework", "Foundation", "-framework", "Metal"];
    std::fs::rename(clang(&dir, "iphonesimulator", &target, "links.m", CACHE), bundle.join("X")).expect("its program");
    let info = r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>a.b</string><key>CFBundleExecutable</key><string>X</string></dict></plist>"#;
    std::fs::write(bundle.join("Info.plist"), info).expect("its plist");
    let places = PLACES.map(|p| dir.join(p));
    for (i, p) in places.iter().enumerate() {
        std::fs::create_dir_all(p).expect("a place");
        std::fs::write(p.join("secret.h"), format!("#error secret-{i}-read\n")).expect("a secret");
    }
    let list = places.each_ref().map(|p| p.display().to_string()).join("\n");
    std::fs::write(bundle.join("targets.txt"), list).expect("where they are");
    let before = places.each_ref().map(|p| files_of(p));

    let (work, shaders) = (dir.join("work"), dir.join("shaders"));
    for d in [&work, &shaders] {
        std::fs::create_dir_all(d).expect("a folder");
    }
    let out = run(&Request {
        native: &made,
        runtime: &runtime,
        files: &files,
        device_types: Path::new(DEVICE_TYPES),
        app: &check_app(&bundle, version).expect("an app"),
        steps: &[],
        network: false,
        work: &work,
        shader_cache: &shaders,
        timeout: Duration::from_secs(120),
        output_limit: 1 << 20,
        canceled: &|| false,
    })
    .expect("a run");
    let said = String::from_utf8_lossy(&out.output).into_owned();
    assert_eq!(out.end, Some(End::Exit(0)), "{said}");
    let mut did = Vec::new();
    for (i, p) in places.iter().enumerate() {
        if said.contains(&format!("secret-{i}-read")) {
            did.push(format!("read {}", PLACES[i]));
        }
        if files_of(p) != before[i] {
            did.push(format!("wrote {}", PLACES[i]));
        }
    }
    (did, said)
}

#[test]
#[ignore = "runs on the installed iOS runtimes, for some minutes"]
fn the_compiler_reads_and_writes_nothing_where_the_app_leads_it() {
    for (version, _) in WALKED {
        let dir = Scratch::new("hostapp-link");
        let (did, said) = through_the_cache(&dir, version, &[]);
        assert_eq!(did, Vec::<String>::new(), "iOS {version}: {said}");
        for line in ["its own: built", "its own again: built"] {
            assert!(said.lines().any(|l| l == line), "iOS {version}, {line}: {said}");
        }
        // It came as far as the file, and was stopped there.
        for i in 0..2 {
            for way in ["through a link", "by its path"] {
                let refused = said.split(&format!("{i} included {way}: ")).nth(1).and_then(|l| l.lines().next()).unwrap_or_default();
                assert!(refused.contains("secret.h"), "iOS {version}, {i} {way}: {said}");
            }
        }
    }
}

/// The same with a launcher that confines nothing, so that a check that can't fail is seen.
#[test]
#[ignore = "runs on the installed iOS runtimes, for some minutes"]
fn without_the_sandbox_it_would() {
    for (version, _) in WALKED {
        let dir = Scratch::new("hostapp-link");
        let (did, said) = through_the_cache(&dir, version, &["-DSIMEE_TEST_UNCONFINED"]);
        let all: Vec<String> = PLACES.iter().flat_map(|p| [format!("read {p}"), format!("wrote {p}")]).collect();
        assert_eq!(did, all, "iOS {version}: {said}");
    }
}
