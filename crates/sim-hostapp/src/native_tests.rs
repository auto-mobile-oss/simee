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
    let made = build(cache, &Toolchain { xcrun: &xcrun, identity: identity.into() }, runtime, &|| false);
    (made, runs.get())
}

#[test]
fn it_is_built_once_and_again_when_xcode_or_the_runtime_changes() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "");
    let cache = dir.join("cache");
    let (first, runs) = go(&cache, &bin, "xcode 1", "24B8117");
    let first = first.expect("built");
    assert_eq!(runs, 3);
    let (again, runs) = go(&cache, &bin, "xcode 1", "24B8117");
    assert_eq!((again.expect("kept"), runs), (first.clone(), 0));
    for (identity, runtime) in [("xcode 2", "24B8117"), ("xcode 1", "23F77")] {
        let (other, runs) = go(&cache, &bin, identity, runtime);
        assert_ne!(other.expect("built"), first);
        assert_eq!(runs, 3, "{identity} {runtime}");
    }
    let args = std::fs::read_to_string(&first.launcher).expect("the launcher's command line");
    assert!(args.contains("--sdk macosx clang") && !args.contains("UNCONFINED"), "{args}");
    assert!(std::fs::read_to_string(&first.library).expect("the library's").contains("--sdk iphonesimulator"));
}

/// Another version of simee, or the same one with another line in one of its sources (a build from a checkout), builds its own.
#[test]
fn a_change_of_simee_is_built_again() {
    let dir = Scratch::new("hostapp-native");
    let bin = fake(&dir, "");
    let made = go(&dir, &bin, "xcode 1", "24B8117").0.expect("built");
    let xcrun = || Command::new(&bin);
    let xcode = Toolchain { xcrun: &xcrun, identity: "xcode 1".into() };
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
    assert_eq!(go(&dir, &bin, "x", "y").1, 3);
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
    let made = build(&dir.join("cache"), &Toolchain { xcrun: &xcrun, identity: "x".into() }, "y", &|| true);
    assert!(made.expect_err("canceled").to_string().contains("canceled"));
}

/// The one list of private names is what the sources use: a method called or replaced by name has to be in it.
#[test]
fn every_private_name_in_the_sources_is_looked_up_first() {
    let names = SOURCES.iter().find(|(n, _)| *n == "names.h").expect("the list").1;
    for (file, text) in SOURCES.iter().filter(|(n, _)| n.ends_with(".m")) {
        for call in ["swap(\"", "swapClass(\"", "dlsym(RTLD_DEFAULT, \""] {
            for at in text.match_indices(call).map(|(i, _)| i + call.len()) {
                let rest: Vec<&str> = text[at..].split('"').collect();
                let name = if call.starts_with("dlsym") { rest[0] } else { rest[2] };
                assert!(names.contains(name), "{file}: {name} isn't in names.h");
            }
        }
    }
}
