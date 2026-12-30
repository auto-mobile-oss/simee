#![allow(clippy::unwrap_used)]

use super::*;

/// What macOS 27's `pkgutil` prints for a package Apple signed (its dates and fingerprints cut).
const APPLE: &str = r#"Package "Xcode.xip":
   Status: signed Apple Software
   Certificate Chain:
    1. Software Update
       Expires: 2029-04-14 21:28:23 +0000
       SHA256 Fingerprint:
           E0 74 D2 04 AC 24 98 E9 DC 90 4A 7B C7 CE D8 46 41 19 B7 9D 05 66 
           80 28 92 05 83 B1 E8 96 EB B4
       ------------------------------------------------------------------------
    2. Apple Software Update Certification Authority
       Expires: 2031-10-15 00:00:00 +0000
       ------------------------------------------------------------------------
    3. Apple Root CA
       Expires: 2035-02-09 21:40:36 +0000
"#;

#[test]
fn only_apples_own_signature_is_accepted() {
    let got = signature(APPLE).unwrap();
    assert_eq!((got.status.as_str(), got.chain.len()), (STATUS, 3));
    let refused = |text: String| signature(&text).unwrap_err();
    // A Developer ID signature ends at Apple Root CA too.
    let developer = APPLE
        .replace("signed Apple Software", "signed by a developer certificate issued by Apple for distribution")
        .replace("1. Software Update", "1. Developer ID Installer: Someone (ABCDE12345)")
        .replace("2. Apple Software Update Certification Authority", "2. Developer ID Certification Authority");
    assert!(refused(developer.clone()).contains("isn't signed by Apple"));
    let mixed = developer.replace("signed by a developer certificate issued by Apple for distribution", STATUS);
    assert!(refused(mixed).contains("Developer ID Installer"));
    assert!(refused(APPLE.replace("signed Apple Software", "no signature")).contains("no signature"));
    assert!(refused(APPLE.replace("signed Apple Software", "signed Apple Software (expired)")).contains("expired"));
    assert!(refused(APPLE.replace("   Status: signed Apple Software\n", "")).contains("no signature status"));
    assert!(refused(format!("{APPLE}   Status: signed Apple Software\n")).contains("2 signature statuses"));
    assert!(refused(APPLE.replace("Certificate Chain:", "Certificates:")).contains("no certificate chain"));
    assert!(refused(APPLE.replace("3. Apple Root CA", "3. Other Root")).contains("Other Root"));
    assert!(refused(APPLE.replace("3. Apple Root CA", "4. Apple Root CA")).contains("isn't in order"));
    assert!(refused(format!("{APPLE}    4. One More\n")).contains("One More"));
    assert!(refused(String::new()).contains("no signature status"));
}

#[test]
fn a_xips_name_says_its_release_and_a_betas_says_none() {
    let v = |a, b, c| Version::new(a, b, c);
    for (name, want) in [
        ("Xcode_27.2.xip", Some((v(27, 2, 0), Flavor::Plain))),
        ("Xcode_27.2_Apple_silicon.xip", Some((v(27, 2, 0), Flavor::AppleSilicon))),
        ("Xcode_26.0.1_Universal.xip", Some((v(26, 0, 1), Flavor::Universal))),
        ("Xcode-27.2.0+27C5048a.xip", Some((v(27, 2, 0), Flavor::Plain))),
        ("xcode_27.XIP", Some((v(27, 0, 0), Flavor::Plain))),
        ("Xcode_27.2_beta_2.xip", None),
        ("Xcode_27.2_beta_2_Universal.xip", None),
        ("Xcode_27.2_Release_Candidate.xip", None),
        ("Xcode_27.2 (1).xip", None),
        ("Xcode_27.2.xip.download", None),
        ("Command_Line_Tools_for_Xcode_27.2.xip", None),
    ] {
        assert_eq!(release_of(name), want, "{name}");
    }
}

#[test]
fn a_folder_gives_the_one_for_this_mac_and_never_guesses() {
    let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let v = Version::new(27, 2, 0);
    let both = names(&["Xcode_27.2_Universal.xip", "Xcode_27.2_Apple_silicon.xip", "Xcode_26.4.xip"]);
    assert_eq!(pick(&both, v, true), Ok("Xcode_27.2_Apple_silicon.xip"));
    assert_eq!(pick(&both, v, false), Ok("Xcode_27.2_Universal.xip"));
    assert!(pick(&names(&["Xcode_27.2_Apple_silicon.xip"]), v, false).unwrap_err().contains("Apple_silicon"));
    assert!(pick(&names(&["Xcode_27.2.xip", "Xcode_27.2.0.xip"]), v, true).unwrap_err().contains("name one of them"));
    let e = pick(&names(&["Xcode_27.2_beta.xip", "notes.txt"]), v, true).unwrap_err();
    assert!(e.contains("Xcode_27.2_beta.xip") && !e.contains("notes.txt"), "{e}");
    assert!(pick(&[], v, true).unwrap_err().contains("no .xip"));
}

#[test]
fn a_source_is_an_absolute_path_and_a_digest_is_64_hex_digits() {
    let xip = std::env::temp_dir().join("Xcode_27.2.xip");
    assert_eq!(Source::parse(&format!(" {} ", xip.display())), Ok(Source::Local(xip)));
    assert!(Source::parse("Downloads/Xcode_27.2.xip").unwrap_err().contains("absolute"));
    for address in ["https://example.com/Xcode_27.2.xip", "s3://bucket/xcode"] {
        assert!(Source::parse(address).unwrap_err().contains("on this host"), "{address}");
    }
    assert_eq!(parse_sha256(&"AB".repeat(32)), Ok("ab".repeat(32)));
    for bad in ["", "ab", &"g".repeat(64), &"a".repeat(65)] {
        assert!(parse_sha256(bad).is_err(), "{bad:?}");
    }
    assert_eq!(app_name(Version::new(27, 2, 0)), "Xcode-27.2.0.app");
}

#[test]
fn an_address_names_a_xip_on_a_server_or_a_bucket_or_a_buckets_folder() {
    let var = |key: &str| (key == "AWS_REGION").then(|| "eu-west-1".into());
    let parse = |text: &str| Source::parse_from(text, &var);
    let bucket =
        |prefix: &str| Cache::S3 { bucket: "farm".into(), prefix: prefix.into(), endpoint: None, region: Some("eu-west-1".into()) };
    let remote = |store, object: Option<&str>| Ok(Source::Remote(Remote { store, object: object.map(str::to_owned) }));
    let base = || "https://farm.example/x".to_owned();
    for (text, want, shown) in [
        (
            " https://farm.example/x/Xcode_27.2.xip?sig=a/b ",
            remote(Cache::Url { base: base(), query: Some("sig=a/b".into()) }, Some("Xcode_27.2.xip")),
            "https://farm.example/x/Xcode_27.2.xip",
        ),
        // A server may serve it under any name.
        ("https://farm.example/x/get", remote(Cache::Url { base: base(), query: None }, Some("get")), "https://farm.example/x/get"),
        ("s3://farm/x/a.xip", remote(bucket("x"), Some("a.xip")), "s3://farm/x/a.xip"),
        ("s3://farm/a.XIP", remote(bucket(""), Some("a.XIP")), "s3://farm/a.XIP"),
        ("s3://farm/x/y/", remote(bucket("x/y"), None), "s3://farm/x/y/"),
        ("s3://farm", remote(bucket(""), None), "s3://farm/"),
        ("s3://farm/", remote(bucket(""), None), "s3://farm/"),
    ] {
        let got = parse(text);
        assert_eq!(got, want, "{text}");
        let Ok(Source::Remote(r)) = got else { panic!("{text}") };
        assert_eq!(r.shown(), shown);
        assert!(!format!("{r:?}").contains("sig="), "{r:?}");
    }
    for (bad, why) in [
        ("http://farm.example/s3cret.xip", "use https"),
        ("https://me:s3cret@farm.example/a.xip", "names credentials"),
        ("https://farm.example/a.xip#s3cret", "fragment"),
        ("https://farm.example?s3cret", "names no file"),
        ("https://farm.example/x/?s3cret", "names no file"),
        ("s3://farm/xcode", "end a folder's address with `/`"),
        ("s3://farm/a.xip?s3cret", "characters other than"),
        ("s3://Farm/a.xip", "lower-case"),
        ("/x/s3cret.xip", "goes in `xip`"),
        ("ftp://farm.example/s3cret.xip", "is the https address"),
    ] {
        let e = parse(bad).unwrap_err();
        let hidden = bad.starts_with("http://") || !e.contains("s3cret");
        assert!(e.contains(why) && hidden, "{bad}: {e}");
    }
}

/// The file Apple serves for 27.2 is called `Xcode_27.2.xip`, with an underscore.
#[test]
fn a_folder_and_the_download_folder_know_the_same_names() {
    let v = Version::new(27, 2, 0);
    let pick = |names: &[&str]| pick(&names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(), v, true).map(str::to_owned);
    for name in ["Xcode_27.2.xip", "Xcode 27.2.xip", "Xcode_27.2 (1).xip", "Xcode_27.2-2.xip"] {
        assert_eq!(named_for(name, v), Some(Flavor::Plain), "{name}");
        assert_eq!(pick(&[name, "Xcode_26.4.xip"]).as_deref(), Ok(name));
    }
    assert_eq!(pick(&["Xcode_27.2 (1).xip", "Xcode_27.2.xip"]).as_deref(), Ok("Xcode_27.2.xip"));
    assert!(pick(&["Xcode_27.2 (1).xip", "Xcode_27.2 (2).xip"]).unwrap_err().contains("name one of them"));
}
