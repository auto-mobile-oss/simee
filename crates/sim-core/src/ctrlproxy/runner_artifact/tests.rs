use super::*;

fn places(x: Option<&str>, checkouts: &[&str], state: Option<&str>) -> Places {
    Places {
        xctestrun: x.map(PathBuf::from),
        checkouts: checkouts.iter().map(PathBuf::from).collect(),
        state_dir: state.map(PathBuf::from),
    }
}

fn listed(c: &[Candidate]) -> Vec<(PathBuf, Source)> {
    c.iter().map(|c| (c.path.clone(), c.source)).collect()
}

const BUILT: &str = "ondevice/out/ios/ctrlproxy/DerivedData/Build/Products";

#[test]
fn names_follow_the_release_layout() {
    assert_eq!(asset_name(Variant::Iphone, "0.4.0"), "simee-ctrlproxy-ios-iphone-0.4.0.tar.gz");
    assert_eq!(asset_name(Variant::Watchos, "0.4.0"), "simee-ctrlproxy-ios-watchos-0.4.0.tar.gz");
    assert_eq!(sha256_name("a.tar.gz"), "a.tar.gz.sha256");
    assert_eq!(unpack_dir(Path::new("/s"), "0.4.0", Variant::Tvos), Path::new("/s/ctrlproxy/0.4.0/ios/tvos"));
    for v in Variant::ALL {
        assert_eq!(Variant::parse(v.name()), Ok(v));
    }
    assert!(Variant::parse("ipad").expect_err("refused").contains("iphone|tvos"));
}

#[test]
fn each_variant_finds_only_its_own_xctestrun() {
    let names: Vec<String> = [
        "AutoMobileTVTest_appletvsimulator.xctestrun",
        "AutoMobileTest_iphonesimulator.xctestrun",
        "Debug-iphonesimulator",
        "AutoMobileTest.txt",
    ]
    .map(String::from)
    .into();
    assert_eq!(find_xctestrun(Variant::Iphone, &names), Some("AutoMobileTest_iphonesimulator.xctestrun"));
    assert_eq!(find_xctestrun(Variant::Tvos, &names), Some("AutoMobileTVTest_appletvsimulator.xctestrun"));
    assert_eq!(find_xctestrun(Variant::Watchos, &names), None);
}

#[test]
fn the_order_is_given_then_checkout_then_fetched() {
    let p = places(Some("/x/a.xctestrun"), &["/src", "/src", "/other"], Some("/s"));
    let s = |p: &str, src| (PathBuf::from(p), src);
    assert_eq!(
        listed(&candidates(&p, Variant::Iphone, "0.4.0")),
        vec![
            s("/x/a.xctestrun", Source::Given),
            s(&format!("/src/{BUILT}"), Source::Checkout),
            s(&format!("/other/{BUILT}"), Source::Checkout),
            s("/s/ctrlproxy/0.4.0/ios/iphone", Source::Fetched),
        ]
    );
    // each combination keeps the same relative order
    assert_eq!(
        listed(&candidates(&places(None, &["/src"], None), Variant::Iphone, "1")),
        vec![s(&format!("/src/{BUILT}"), Source::Checkout)]
    );
    assert_eq!(
        listed(&candidates(&places(Some("/g"), &[], Some("/s")), Variant::Visionos, "1")),
        vec![s("/g", Source::Given), s("/s/ctrlproxy/1/ios/visionos", Source::Fetched)]
    );
    assert_eq!(
        listed(&candidates(&places(None, &["/src"], Some("/s")), Variant::Iphone, "1")),
        vec![s(&format!("/src/{BUILT}"), Source::Checkout), s("/s/ctrlproxy/1/ios/iphone", Source::Fetched)]
    );
    assert!(candidates(&Places::default(), Variant::Iphone, "0.4.0").is_empty());
}

#[test]
fn plan_takes_the_first_that_exists_else_downloads() {
    let c = candidates(&places(None, &["/src"], Some("/s")), Variant::Iphone, "0.4.0");
    let on = |want: &'static str| move |p: &Path| p == Path::new(want);
    assert_eq!(plan(&c, on("/src/ondevice/out/ios/ctrlproxy/DerivedData/Build/Products")), Step::Use(c[0].clone()));
    assert_eq!(plan(&c, on("/s/ctrlproxy/0.4.0/ios/iphone")), Step::Use(c[1].clone()));
    assert_eq!(plan(&c, |_| false), Step::Fetch);
    assert_eq!(plan(&[], |_| true), Step::Fetch);
}

#[test]
fn a_named_xctestrun_is_used_even_when_missing() {
    let c = candidates(&places(Some("/x/a.xctestrun"), &["/src"], Some("/s")), Variant::Iphone, "0.4.0");
    assert_eq!(plan(&c, |p| p != Path::new("/x/a.xctestrun")), Step::Use(c[0].clone()));
}

#[test]
fn a_sha256_mismatch_is_refused_and_the_file_deleted() {
    let asset = asset_name(Variant::Iphone, "0.4.0");
    let good = "ab".repeat(32);
    assert_eq!(check_sha256(&asset, &format!("{good}  {asset}\n"), &good), Checked::Keep);
    assert_eq!(check_sha256(&asset, &good.to_uppercase(), &good), Checked::Keep);
    let Checked::Delete(why) = check_sha256(&asset, &format!("{good}  {asset}"), &"cd".repeat(32)) else { panic!("mismatch") };
    assert!(why.contains("deleted") && why.contains(&good), "{why}");
    assert!(matches!(check_sha256(&asset, "", &good), Checked::Delete(_)));
    assert!(matches!(check_sha256(&asset, &format!("{good}  other.tar.gz"), &good), Checked::Delete(_)));
}

#[test]
fn the_digest_is_computed_with_the_shared_helper() {
    let hex = sha256_hex(&b"abc"[..]).expect("hash");
    assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(check_sha256("a.tar.gz", &hex, &hex), Checked::Keep);
}

#[test]
fn unsafe_entry_names_and_links_are_refused() {
    use EntryKind::*;
    assert_eq!(
        check_entries([
            ("AutoMobileTest_x.xctestrun", File),
            ("Debug-iphonesimulator/A.app/", Dir),
            ("Debug-iphonesimulator/A.app/Info.plist", File)
        ]),
        Ok(())
    );
    for (name, kind, word) in [
        ("../x", File, ".."),
        ("a/../../x", File, ".."),
        ("a\\..\\x", File, ".."),
        ("/abs", File, "absolute"),
        ("C:/x", File, "absolute"),
        ("Debug/link", Symlink, "link"),
        ("Debug/hard", Hardlink, "link"),
        ("dev", Other, "not a file"),
        ("", File, "usable"),
    ] {
        let e = check_entries([("ok", File), (name, kind)]).expect_err(name);
        assert!(e.contains(word), "{name}: {e}");
    }
    assert!(check_entries(std::iter::empty()).is_err());
    // a name that merely contains dots is fine
    assert_eq!(check_entries([("a..b/c", File)]), Ok(()));
}

#[test]
fn a_bundle_of_another_version_is_refused() {
    let p = Path::new("/x/Runner.app");
    assert_eq!(check_version(p, Some("0.4.0"), "0.4.0"), Ok(()));
    assert!(check_version(p, Some("0.3.9"), "0.4.0").expect_err("refused").contains("0.3.9"));
    let e = check_version(p, Some("0.3.9"), "0.4.0").expect_err("refused");
    assert!(e.contains("runner bundle") && !e.contains("APK") && !e.contains("versionName"), "{e}");
    let e = check_version(p, None, "0.4.0").expect_err("refused");
    assert!(e.contains("can't be read") && !e.contains("APK") && !e.contains("versionName"), "{e}");
}

#[test]
fn the_runner_path_resolves_from_the_fixture_xctestrun() {
    let xml = std::fs::read_to_string(format!("{}/testdata/ctrlproxy/ios-runner.xctestrun", env!("CARGO_MANIFEST_DIR"))).expect("fixture");
    let dir = built_dir(Path::new("/src"));
    let r = super::super::ios::runner(&xml, &dir).expect("runner");
    assert_eq!(r.runner_app, dir.join("Debug-iphonesimulator/CtrlProxyUITests-Runner.app"));
}
