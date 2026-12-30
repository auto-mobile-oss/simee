#![allow(clippy::unwrap_used)]
use std::io::ErrorKind;

use sim_core::support::Version;

use super::*;
use crate::xcode_version::MAX_FILE;

fn read_of(files: &[(&str, &str)], p: &Path) -> IoResult<String> {
    files.iter().find(|(f, _)| Path::new(f) == p).map(|(_, t)| (*t).to_owned()).ok_or_else(|| ErrorKind::NotFound.into())
}

/// [`find`] over a list of files, `/home/u` being the home folder.
fn look(start: &str, files: &[(&str, &str)], repos: &[&str]) -> Option<Wanted> {
    let is_repo = |d: &Path| repos.iter().any(|r| Path::new(r) == d);
    find(Path::new(start), Some(Path::new("/home/u")), |p| read_of(files, p), is_repo)
}

/// [`find_digest`] over the same, `/home/u/p` being a repository's root.
fn digest(version: (u32, u32), start: &str, files: &[(&str, &str)]) -> Digest {
    let version = Version::new(version.0, version.1, 0);
    let is_repo = |d: &Path| d == Path::new("/home/u/p");
    find_digest(version, Path::new(start), Some(Path::new("/home/u")), |p| read_of(files, p), is_repo)
}

fn release(w: Option<Wanted>) -> Option<String> {
    w.map(|w| w.pin.unwrap().raw)
}

#[test]
fn the_nearest_file_wins_whichever_kind_it_is() {
    let files = [("/home/u/p/.xcode-version", "26.6"), ("/home/u/p/app/.simee/tooling.toml", "xcode = \"27.2\"")];
    let w = look("/home/u/p/app/src", &files, &[]).unwrap();
    assert_eq!(w.file, Path::new("/home/u/p/app").join(".simee").join("tooling.toml"));
    assert_eq!(release(Some(w)).as_deref(), Some("27.2"));
    assert_eq!(release(look("/home/u/p/lib", &files, &[])).as_deref(), Some("26.6"));
    // A tooling file that says nothing about Xcode doesn't end the walk.
    let files = [("/home/u/p/.xcode-version", "26.6"), ("/home/u/p/app/.simee/tooling.toml", "runtimes = [\"ios 18.6\"]")];
    assert_eq!(release(look("/home/u/p/app", &files, &[])).as_deref(), Some("26.6"));
}

#[test]
fn in_one_directory_xcode_version_decides_and_a_different_release_is_reported() {
    let at = |toml| look("/home/u/p", &[("/home/u/p/.xcode-version", "27.2"), ("/home/u/p/.simee/tooling.toml", toml)], &[]).unwrap();
    let w = at("xcode = \"26.6\"");
    assert_eq!((w.pin.unwrap().raw, w.other.unwrap().1), ("27.2".to_owned(), "26.6".to_owned()));
    assert_eq!(at("xcode = \"27.2.0\"").other, None, "the same release");
    let broken = at("xcode = [");
    assert!(broken.pin.is_ok() && broken.other.is_none(), "the file that decides is fine");
}

#[test]
fn a_digest_goes_with_the_release_its_file_names_whichever_release_the_project_uses() {
    let sha = "a".repeat(64);
    let line = format!("xcode_xip_sha256 = \"{sha}\"");
    let both = |v: (u32, u32), version: &str, toml: &str| {
        digest(v, "/home/u/p", &[("/home/u/p/.xcode-version", version), ("/home/u/p/.simee/tooling.toml", toml)])
    };
    let (new, old) = ((27, 2), (26, 6));
    let want = Ok(Some((Path::new("/home/u/p").join(".simee").join("tooling.toml"), sha.clone())));
    // Without a release of its own it is that of the `.xcode-version` beside it.
    assert_eq!(both(new, "27.2", &line), want);
    assert_eq!(both(old, "27.2", &line), Ok(None));
    assert_eq!(both(new, "27.2 beta 2", &line), Ok(None));
    assert_eq!(digest(new, "/home/u/p", &[("/home/u/p/.simee/tooling.toml", line.as_str())]), Ok(None));
    // With one it is that one's, whatever `.xcode-version` says.
    let named = |release: &str| format!("xcode = \"{release}\"\n{line}");
    for beside in ["27.2", "26.6", "latest"] {
        assert_eq!(both(new, beside, &named("27.2.0")), want, "{beside}");
        assert_eq!(both(old, beside, &named("27.2")), Ok(None), "{beside}");
    }
    assert_eq!(both(new, "27.2", &named("27.2 beta 2")), Ok(None));
    assert_eq!(both(new, "27.2", "xcode = \"27.2\""), Ok(None));
    // `.xcode-version` still decides which one is used.
    let other = named("26.6");
    let files = [("/home/u/p/.xcode-version", "27.2"), ("/home/u/p/.simee/tooling.toml", other.as_str())];
    assert_eq!(digest(old, "/home/u/p", &files), want);
    assert_eq!(release(look("/home/u/p", &files, &[])).as_deref(), Some("27.2"));
}

#[test]
fn a_digest_that_names_no_release_is_found_to_be_told_of() {
    let line = format!("xcode_xip_sha256 = \"{}\"", "a".repeat(64));
    let own = format!("xcode = \"27.2\"\n{line}");
    let unnamed = |files: &[(&str, &str)]| {
        let is_repo = |d: &Path| d == Path::new("/home/u/p");
        find_unnamed_digest(Path::new("/home/u/p/app"), Some(Path::new("/home/u")), |p| read_of(files, p), is_repo)
    };
    let root = "/home/u/p/.simee/tooling.toml";
    // Only a `.xcode-version` beside it names its release, not one below.
    let files = [(root, line.as_str()), ("/home/u/p/app/.xcode-version", "27.2")];
    assert_eq!(unnamed(&files), Some(Path::new("/home/u/p").join(".simee").join("tooling.toml")));
    assert_eq!(digest((27, 2), "/home/u/p/app", &files), Ok(None), "it stays unused");
    assert_eq!(unnamed(&[(root, line.as_str()), ("/home/u/p/.xcode-version", "27.2")]), None);
    assert_eq!(unnamed(&[(root, own.as_str())]), None);
    assert_eq!(unnamed(&[("/home/u/.simee/tooling.toml", line.as_str())]), None, "above the repository's root");
}

#[test]
fn a_digest_is_looked_for_up_to_the_repository_root() {
    let toml = |release: &str, digit: &str| format!("xcode = \"{release}\"\nxcode_xip_sha256 = \"{}\"", digit.repeat(64));
    let at = |dir: &str, digit: &str| Ok(Some((Path::new(dir).join(".simee").join("tooling.toml"), digit.repeat(64))));
    let (root, near, above, other) = (toml("27.2", "a"), toml("27.2", "b"), toml("26.4", "c"), toml("26.6", "d"));
    let (root, near) = (("/home/u/p/.simee/tooling.toml", root.as_str()), ("/home/u/p/app/.simee/tooling.toml", near.as_str()));
    let above = ("/home/u/.simee/tooling.toml", above.as_str());
    // Past a nearer file that names the release, or another one, and has no digest for it.
    let start = "/home/u/p/app/src";
    for file in [
        ("/home/u/p/app/.xcode-version", "27.2"),
        ("/home/u/p/app/.xcode-version", "latest"),
        ("/home/u/p/app/.simee/tooling.toml", "xcode = \"27.2\""),
        ("/home/u/p/app/.simee/tooling.toml", other.as_str()),
    ] {
        assert_eq!(digest((27, 2), start, &[file, root]), at("/home/u/p", "a"), "{file:?}");
    }
    assert_eq!(digest((27, 2), start, &[near, root]), at("/home/u/p/app", "b"), "the nearest wins");
    // The root ends it, as it does the walk for the release.
    assert_eq!(digest((26, 4), start, &[root, above]), Ok(None));
    assert_eq!(digest((26, 4), "/home/u/q", &[above]), at("/home/u", "c"));
}

#[test]
fn a_tooling_file_that_does_not_read_ends_the_search_for_a_digest() {
    let line = format!("xcode_xip_sha256 = \"{}\"", "a".repeat(64));
    let own = format!("xcode = \"27.2\"\n{line}");
    let near = ("/home/u/p/app/.simee/tooling.toml", own.as_str());
    let named = ("/home/u/p/app/.xcode-version", "27.2");
    for (toml, why) in [("xcode = [", "valid TOML"), ("xcode_xip_sha256 = \"12\"", "64")] {
        let broken = ("/home/u/p/.simee/tooling.toml", toml);
        // It may name any release, so it stands in the way of each.
        for version in [(27, 2), (26, 6)] {
            let e = digest(version, "/home/u/p/app", &[named, broken]).unwrap_err();
            assert!(e.contains(why) && e.contains("tooling.toml"), "{e}");
        }
        assert!(digest((27, 2), "/home/u/p/app", &[near, broken]).unwrap().is_some(), "a nearer one has it");
    }
    // Which release a digest without one is of can't be told.
    let files = [("/home/u/p/.xcode-version", "latest"), ("/home/u/p/.simee/tooling.toml", line.as_str())];
    let e = digest((27, 2), "/home/u/p", &files).unwrap_err();
    assert!(e.contains("not a version") && e.contains("tooling.toml") && e.contains(".xcode-version"), "{e}");
    let denied = |_: &Path| -> IoResult<String> { Err(ErrorKind::PermissionDenied.into()) };
    assert!(find_digest(Version::new(27, 2, 0), Path::new("/p"), None, denied, |_| false).unwrap_err().contains("couldn't be read"));
}

#[test]
fn the_walk_ends_at_the_home_folder_and_at_the_repository_root() {
    let above = [("/home/.xcode-version", "26.6"), ("/.xcode-version", "15.4")];
    assert_eq!(look("/home/u/p", &above, &[]), None);
    assert_eq!(release(look("/srv/p", &above, &[])).as_deref(), Some("15.4"), "outside the home folder and any repository");
    let home = [("/home/u/.xcode-version", "26.6")];
    assert_eq!(release(look("/home/u/p", &home, &[])).as_deref(), Some("26.6"), "the home folder itself is looked in");
    assert_eq!(look("/home/u/p/src", &home, &["/home/u/p"]), None, "a repository's root ends it first");
    let root = [("/home/u/p/.xcode-version", "27.2")];
    assert_eq!(release(look("/home/u/p/src", &root, &["/home/u/p"])).as_deref(), Some("27.2"), "the root itself is looked in");
}

#[test]
fn a_file_that_does_not_read_ends_the_walk_and_says_why() {
    let parent = ("/home/u/.xcode-version", "26.6");
    for (file, text, why) in [
        ("/home/u/p/.xcode-version", "", "empty"),
        ("/home/u/p/.xcode-version", "latest", "not a version"),
        ("/home/u/p/.simee/tooling.toml", "xcode = [", "valid TOML"),
        ("/home/u/p/.simee/tooling.toml", "xcode = 27", "string"),
        ("/home/u/p/.simee/tooling.toml", "xcode = \"27.2\"\nxcode_xip_sha256 = \"12\"", "64"),
    ] {
        let w = look("/home/u/p", &[parent, (file, text)], &[]).unwrap();
        let Pick { choice, warning } = pick(&w, &[app("/A/Xcode.app", Source::Installed, (26, 6, 0))]);
        let warning = warning.unwrap();
        assert!(choice.is_none() && warning.contains(why) && warning.contains(&w.file.display().to_string()), "{text:?}: {warning}");
    }
    let denied = |_: &Path| -> IoResult<String> { Err(ErrorKind::PermissionDenied.into()) };
    let w = find(Path::new("/home/u/p"), None, denied, |_| false).unwrap();
    assert!(w.pin.unwrap_err().contains("couldn't be read"));
    let file_named_simee = |_: &Path| -> IoResult<String> { Err(ErrorKind::NotADirectory.into()) };
    assert_eq!(find(Path::new("/home/u/p"), None, file_named_simee, |_| false), None);
}

#[test]
fn the_real_reader_takes_only_a_small_regular_file() {
    let d = sim_core::scratch::Scratch::new("simee-project-xcode");
    std::fs::create_dir_all(d.join("p/src/.xcode-version")).unwrap();
    std::fs::create_dir_all(d.join("p/.git")).unwrap();
    std::fs::write(d.join(".xcode-version"), "15.4").unwrap();
    assert!(read_up(&d.join("p/src")).unwrap().pin.unwrap_err().contains("isn't a file"));
    assert_eq!(read_up(&d.join("p")), None, "the repository's root ends the walk");
    std::fs::write(d.join("p/.xcode-version"), "27.2\n").unwrap();
    assert_eq!(release(read_up(&d.join("p"))).as_deref(), Some("27.2"));
    let line = format!("xcode_xip_sha256 = \"{}\"", "a".repeat(64));
    std::fs::create_dir(d.join("p/.simee")).unwrap();
    std::fs::write(d.join("p/.simee/tooling.toml"), line).unwrap();
    let (file, _) = read_digest_up(&d.join("p"), Version::new(27, 2, 0)).unwrap().unwrap();
    assert_eq!(file, d.join("p").join(".simee").join("tooling.toml"));
    std::fs::write(d.join("p/.xcode-version"), "#".repeat(MAX_FILE as usize + 1)).unwrap();
    assert!(read_up(&d.join("p")).unwrap().pin.unwrap_err().contains("larger than"));
    std::fs::write(d.join("p/.xcode-version"), [0xff, 0xfe]).unwrap();
    assert!(read_up(&d.join("p")).unwrap().pin.unwrap_err().contains("couldn't be read"));
}

fn app(app: &str, source: Source, (a, b, c): (u32, u32, u32)) -> Candidate {
    Candidate { dir: format!("{app}/Contents/Developer"), source, exists: true, simulator_kit: true, version: Some(Version::new(a, b, c)) }
}

fn wants(text: &str) -> Wanted {
    Wanted { file: PathBuf::from("/p/.xcode-version"), pin: Ok(xcode_version::parse(text).unwrap()), other: None }
}

/// The app `text` selects from `pool`, and the warning.
fn picked(text: &str, pool: &[Candidate]) -> (Option<String>, Option<String>) {
    let p = pick(&wants(text), pool);
    (p.choice.map(|c| xcode_app(&c.dir).unwrap().to_owned()), p.warning)
}

#[test]
fn an_installed_release_is_selected_without_a_warning_and_the_reason_names_the_file() {
    let pool = [
        app("/A/Xcode.app", Source::Installed, (26, 6, 0)),
        app("/A/Xcode-26.5.app", Source::Installed, (26, 5, 0)),
        app("/A/Xcode-27.app", Source::Installed, (27, 0, 0)),
    ];
    assert_eq!(picked("26.5", &pool), (Some("/A/Xcode-26.5.app".into()), None));
    assert_eq!(picked("27", &pool), (Some("/A/Xcode-27.app".into()), None), "27 is 27.0");
    let c = pick(&wants("26.5"), &pool).choice.unwrap();
    assert_eq!((c.source, c.reason.as_str()), (Source::Project, "/p/.xcode-version pins Xcode 26.5"));
}

#[test]
fn a_missing_release_falls_back_to_the_newest_newer_one_of_its_major_and_warns() {
    let pool = [
        app("/A/Xcode-26.5.1.app", Source::Installed, (26, 5, 1)),
        app("/A/Xcode.app", Source::Installed, (26, 6, 0)),
        app("/A/Xcode-27.app", Source::Installed, (27, 1, 0)),
    ];
    let (got, warning) = picked("26.5", &pool);
    assert_eq!(got.as_deref(), Some("/A/Xcode.app"));
    let warning = warning.unwrap();
    assert!(warning.contains("/p/.xcode-version pins Xcode 26.5") && warning.contains("isn't installed") && warning.contains("26.6"));
    // A patch counts too: 26.5.1 isn't 26.5.
    assert!(picked("26.5", &pool[..1]).1.unwrap().contains("26.5.1"));
}

#[test]
fn an_older_minor_and_another_major_are_never_selected() {
    let pool = [app("/A/Xcode.app", Source::Installed, (26, 4, 0)), app("/A/Xcode-27.app", Source::Installed, (27, 1, 0))];
    for want in ["26.5", "25.0", "28"] {
        let (got, warning) = picked(want, &pool);
        let warning = warning.unwrap();
        assert!(got.is_none() && warning.contains("26.4") && warning.contains("27.1"), "{want}: {warning}");
    }
    assert!(picked("26.5", &[]).1.unwrap().contains("no Xcode is"));
}

#[test]
fn an_app_without_simulator_kit_or_that_is_gone_is_not_selected() {
    let bare = Candidate { simulator_kit: false, ..app("/A/Xcode-26.5.app", Source::Installed, (26, 5, 0)) };
    let gone = Candidate { exists: false, ..app("/A/Xcode-gone.app", Source::Pinned, (26, 5, 0)) };
    let (got, warning) = picked("26.5", &[gone, bare]);
    assert_eq!(got, None);
    assert!(warning.unwrap().contains("26.5 without SimulatorKit"));
}

#[test]
fn of_several_apps_of_one_release_the_users_own_choice_comes_first_and_a_beta_last() {
    let v = (27, 2, 0);
    let (small, big) = (app("/A/Xcode-27.2.app", Source::Installed, v), app("/A/Xcode.app", Source::Installed, v));
    assert_eq!(picked("27.2", &[big.clone(), small.clone()]).0.as_deref(), Some("/A/Xcode-27.2.app"));
    let link = app("/B/Xcode.app", Source::Link, v);
    assert_eq!(picked("27.2", &[small.clone(), link.clone()]).0.as_deref(), Some("/B/Xcode.app"));
    let pin = app("/C/Xcode.app", Source::Pinned, v);
    assert_eq!(picked("27.2", &[small.clone(), link, pin]).0.as_deref(), Some("/C/Xcode.app"));
    let beta = app("/A/Xcode-27.2.0-Beta.3.app", Source::Link, v);
    let pool = [beta, small];
    assert_eq!(picked("27.2", &pool).0.as_deref(), Some("/A/Xcode-27.2.app"));
    assert_eq!(picked("27.2 Beta 3", &pool), (Some("/A/Xcode-27.2.0-Beta.3.app".into()), None));
}

#[test]
fn a_beta_stands_in_for_a_missing_release_only_when_no_final_one_can() {
    let beta = app("/A/Xcode-26.7-beta.app", Source::Link, (26, 7, 0));
    let pool = [beta.clone(), app("/A/Xcode-26.6.app", Source::Installed, (26, 6, 0))];
    assert_eq!(picked("26.5", &pool).0.as_deref(), Some("/A/Xcode-26.6.app"));
    let (got, warning) = picked("26.6.1", &pool);
    assert_eq!(got.as_deref(), Some("/A/Xcode-26.7-beta.app"), "the final one is older");
    assert!(warning.unwrap().contains("a beta"));
}

#[test]
fn a_beta_for_a_final_release_and_the_reverse_are_warned_of() {
    let beta = [app("/A/Xcode-27.2-beta.app", Source::Installed, (27, 2, 0))];
    let (got, warning) = picked("27.2", &beta);
    let warning = warning.unwrap();
    assert!(got.is_some() && warning.contains("/A/Xcode-27.2-beta.app is a beta"), "{warning}");
    let (got, warning) = picked("27.2 Beta 3", &[app("/A/Xcode.app", Source::Installed, (27, 2, 0))]);
    let warning = warning.unwrap();
    assert!(got.is_some() && warning.contains("/A/Xcode.app isn't a beta"), "{warning}");
}

#[test]
fn a_second_file_that_disagrees_is_named_in_the_warning() {
    let w = Wanted { other: Some((PathBuf::from("/p/.simee/tooling.toml"), "26.6".into())), ..wants("27.2") };
    let p = pick(&w, &[app("/A/Xcode.app", Source::Installed, (27, 2, 0))]);
    assert!(p.choice.is_some() && p.warning.unwrap().contains("/p/.simee/tooling.toml names 26.6"));
}
