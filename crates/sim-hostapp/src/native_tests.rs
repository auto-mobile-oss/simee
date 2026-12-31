use std::cell::Cell;

use sim_core::scratch::Scratch;
use sim_core::script::write_script;

use super::*;

/// An `xcrun` that writes its arguments to the file `-o` names, after `body`.
fn fake(dir: &Path, body: &str) -> PathBuf {
    let bin = dir.join("xcrun");
    write_script(
        &bin,
        &format!("{body}\nall=\"$*\"\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done\necho \"$all\" > \"$out\"\n"),
    );
    bin
}

fn go(cache: &Path, bin: &Path, identity: &str, runtime: &str) -> (Result<Native>, usize) {
    let runs = Cell::new(0);
    let xcrun = || {
        runs.set(runs.get() + 1);
        Command::new(bin)
    };
    let made = build(
        cache,
        &Toolchain { xcrun: &xcrun, identity: identity.into(), developer_dir: "/X/Contents/Developer".into() },
        runtime,
        &|| false,
    );
    (made, runs.get())
}

#[test]
fn it_is_built_once_and_again_when_xcode_or_the_runtime_changes() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "");
    let cache = dir.join("cache");
    let (first, runs) = go(&cache, &bin, "xcode 1", "24B8117");
    let first = first.expect("built");
    assert_eq!(runs, 4);
    let (again, runs) = go(&cache, &bin, "xcode 1", "24B8117");
    assert_eq!((again.expect("kept"), runs), (first.clone(), 0));
    for (identity, runtime) in [("xcode 2", "24B8117"), ("xcode 1", "23F77")] {
        let (other, runs) = go(&cache, &bin, identity, runtime);
        assert_ne!(other.expect("built"), first);
        assert_eq!(runs, 4, "{identity} {runtime}");
    }
    let args = std::fs::read_to_string(&first.launcher).expect("the launcher's command line");
    assert!(args.contains("--sdk macosx clang") && !args.contains("-D"), "{args}");
    assert!(std::fs::read_to_string(&first.library).expect("the library's").contains("--sdk iphonesimulator"));
}

/// Another version of simee, or the same one with another line in one of its sources (a build from a checkout), builds its own.
#[test]
fn a_change_of_simee_is_built_again() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "");
    let made = go(&dir, &bin, "xcode 1", "24B8117").0.expect("built");
    let xcrun = || Command::new(&bin);
    let xcode = Toolchain { xcrun: &xcrun, identity: "xcode 1".into(), developer_dir: "/X".into() };
    let of = |simee: &str, sources: &[(&str, &str)]| directory(&dir, &xcode, "24B8117", simee, sources);
    let this = env!("CARGO_PKG_VERSION");
    assert_eq!(made, Native::at(&of(this, &SOURCES)), "the build is where this simee looks");
    let mut seen = vec![of(this, &SOURCES), of("999.0.0", &SOURCES)];
    for i in 0..SOURCES.len() {
        let mut sources = SOURCES;
        let changed = format!("{}\n", sources[i].1);
        sources[i].1 = &changed;
        seen.push(of(this, &sources));
    }
    for (i, one) in seen.iter().enumerate() {
        assert!(!seen[..i].contains(one), "{i}: {}", one.display());
        assert_eq!(Native::at(one).is_built(), i == 0, "only this simee's is there");
    }
}

#[test]
fn a_file_that_went_missing_is_built_again() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "");
    let made = go(&dir, &bin, "x", "y").0.expect("built");
    std::fs::remove_file(&made.library).expect("removed");
    assert_eq!(go(&dir, &bin, "x", "y").1, 4);
    assert!(made.library.is_file());
}

#[test]
fn what_xcode_lacks_is_said_plainly() {
    let dir = Scratch::new("hostapp-native");
    for (said, wants) in [
        ("You have not agreed to the Xcode license agreements.", "`sudo xcodebuild -license`"),
        ("xcrun: error: SDK \"iphonesimulator\" cannot be located", "hasn't got the iOS simulator SDK"),
        ("run 'xcodebuild -runFirstLaunch'", "hasn't finished its setup"),
        ("steps.m:1: error: no", "that failed: steps.m:1: error: no"),
    ] {
        let bin = fake(&dir, &format!("cat <<'X'\n{said}\nX\nexit 69"));
        let e = go(&dir.join("cache"), &bin, said, "y").0.expect_err("not built").to_string();
        assert!(e.contains(wants), "{e}");
    }
}

#[test]
fn a_cancel_ends_the_build() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "sleep 60");
    let xcrun = || Command::new(&bin);
    let made = build(&dir.join("cache"), &Toolchain { xcrun: &xcrun, identity: "x".into(), developer_dir: "/X".into() }, "y", &|| true);
    assert!(made.expect_err("canceled").to_string().contains("canceled"));
}

/// The compilers get what they need and nothing else of simee's environment, whatever it says.
#[test]
fn the_compilers_get_none_of_simees_environment() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, &format!("/usr/bin/env >> '{}'", dir.join("env").display()));
    let xcrun = || {
        let mut c = Command::new(&bin);
        c.env("CCC_OVERRIDE_OPTIONS", "+-DX").env("SDKROOT", "/elsewhere");
        c
    };
    let xcode = Toolchain { xcrun: &xcrun, identity: "x".into(), developer_dir: "/X/Contents/Developer".into() };
    build(&dir.join("cache"), &xcode, "y", &|| false).expect("built");
    let env = std::fs::read_to_string(dir.join("env")).expect("what it got");
    // The shell that the fake is adds some of its own.
    let own = ["PWD", "OLDPWD", "SHLVL", "_", "__CF_USER_TEXT_ENCODING"];
    let got: std::collections::BTreeSet<&str> = env.lines().filter_map(|l| l.split('=').next()).filter(|n| !own.contains(n)).collect();
    assert_eq!(got.into_iter().collect::<Vec<_>>(), ["DEVELOPER_DIR", "PATH"], "{env}");
    assert!(env.contains("DEVELOPER_DIR=/X/Contents/Developer"));
}

/// Nothing at build time and nothing in the environment makes a launcher confine less: only its MODE argument, which simee gives.
#[test]
fn the_launchers_source_has_no_switch() {
    let launcher = SOURCES.iter().find(|(n, _)| *n == "launch.c").expect("the launcher").1;
    for word in ["#if", "getenv", "TEST"] {
        assert!(!launcher.contains(word), "{word}");
    }
}

#[test]
fn builds_of_long_ago_are_removed_when_another_is_made() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "");
    let old = go(&dir, &bin, "xcode 1", "y").0.expect("built");
    let recent = go(&dir, &bin, "xcode 2", "y").0.expect("built");
    let of = |n: &Native| n.launcher.parent().expect("its directory").to_owned();
    let long_ago = std::time::SystemTime::now() - KEPT - Duration::from_secs(60);
    std::fs::File::open(of(&old)).and_then(|d| d.set_modified(long_ago)).expect("made old");
    std::fs::create_dir(dir.join("other")).expect("something else");
    let this = go(&dir, &bin, "xcode 3", "y").0.expect("built");
    assert!(!of(&old).exists() && recent.is_built() && this.is_built() && dir.join("other").exists());
}

/// What the sources ask the Objective-C runtime or the loader for by a name in quotes is in the one list, which is checked before
/// anything is changed; or it is here, since a missing one is allowed for where it is used. A private method called as a
/// plain message (`[x _name]`) isn't seen by this.
#[test]
fn a_private_name_in_quotes_is_looked_up_first() {
    const ALLOWED_FOR: [&str; 3] = ["BKSWorkspace", "_accessibilityAutomationType", "accessibilityPlaceholderValue"];
    let names = SOURCES.iter().find(|(n, _)| *n == "names.h").expect("the list").1;
    // The call, and which text in quotes after it is the name.
    let calls = [
        ("swap(\"", 2),
        ("swapClass(\"", 2),
        ("dlsym(RTLD_DEFAULT, \"", 0),
        ("objc_getClass(\"", 0),
        ("NSClassFromString(@\"", 0),
        ("sel_registerName(\"", 0),
        ("NSSelectorFromString(@\"", 0),
    ];
    let mut missing = Vec::new();
    for (file, text) in SOURCES.iter().filter(|(n, _)| n.ends_with(".m") || *n == "ports.c") {
        for (call, nth) in calls {
            for at in text.match_indices(call).map(|(i, _)| i + call.len()) {
                let name = text[at..].split('"').nth(nth).expect("a name");
                let listed = ["\"", "\"-", "\"+"].iter().any(|before| names.contains(&format!("{before}{name}\"")));
                if !listed && !ALLOWED_FOR.contains(&name) {
                    missing.push(format!("{file}: {name}"));
                }
            }
        }
    }
    assert_eq!(missing, Vec::<String>::new());
}
