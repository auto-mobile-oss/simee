use std::io::Cursor;

use super::testing::{apk, elf};
use super::*;
use crate::axml::testing::Value::{Bool, Int, Resource, Text};
use crate::axml::testing::{Element, Value};

const CERT: &[u8] = b"my certificate";

fn parsed(file: &str, bytes: &[u8]) -> Apk {
    read(file, &mut Cursor::new(bytes), bytes.len() as u64).expect("a zip")
}

type Attrs<'a> = Vec<(&'a str, Value<'a>)>;

fn root<'a>(more: &[(&'a str, Value<'a>)]) -> Attrs<'a> {
    [&[("package", Text("com.example.app")), ("android:versionCode", Int(7))], more].concat()
}

/// A base APK of version 7 that runs from API 24, with more manifest attributes and elements.
fn base(attrs: &[(&str, Value<'_>)], elements: &[Element<'_>], files: &[(&str, &[u8], bool)]) -> Apk {
    let root = root(attrs);
    let sdk: Element<'_> = ("uses-sdk", &[("android:minSdkVersion", Int(24))]);
    parsed("base.apk", &apk(&[&[("manifest", root.as_slice()), sdk], elements].concat(), files, Some(CERT)))
}

fn split(file: &str, attrs: &[(&str, Value<'_>)], files: &[(&str, &[u8], bool)]) -> Apk {
    parsed(file, &apk(&[("manifest", &root(attrs))], files, Some(CERT)))
}

/// A device of `api` with `page` bytes a page, arm64, without the app.
fn device(api: u32, page: u64) -> DeviceFacts {
    DeviceFacts { api: Some(api), abis: vec!["arm64-v8a".into(), "armeabi-v7a".into()], page_size: Some(page), installed: None }
}

fn codes(r: &Report) -> Vec<(Code, Severity, &str)> {
    r.findings.iter().map(|f| (f.code, f.severity, f.file.as_str())).collect()
}

use Severity::{MayFail, WillFail};

#[test]
fn a_good_apk_and_its_splits_have_no_findings() {
    let good = elf(&[16384, 65536]);
    let alone = base(
        &[],
        &[("application", &[])],
        &[
            ("lib/arm64-v8a/liba.so", &good, true),
            ("lib/arm64-v8a/libb.so", &good, false),
            ("lib/armeabi-v7a/liba.so", b"32-bit", true),
            ("lib/armeabi-v7a/libb.so", b"32-bit", true),
        ],
    );
    assert_eq!(alone.unread, Vec::<String>::new());
    assert_eq!(alone.libraries[0].align, Some(16384), "read through deflate, the smallest segment's");
    for page in [4096, 16384] {
        let mut facts = device(35, page);
        facts.installed = Some(Ok(alone.signing.clone().expect("signed").certificates));
        assert_eq!(check(std::slice::from_ref(&alone), Some(&facts)), Report::default(), "{page}");
    }
    let alone = check(&[alone], None);
    assert_eq!((alone.verdict(), alone.findings.len()), ("nothing_found", 0));
    let skipped: Vec<Check> = alone.not_checked.iter().map(|s| s.check).collect();
    assert_eq!(skipped, [Check::Abis, Check::ApiLevel, Check::Signature], "it says what needs a device");

    let apks = [
        split(
            "config.arm64.apk",
            &[("split", Text("config.arm64_v8a")), ("android:splitTypes", Text("base__abi"))],
            &[("lib/arm64-v8a/liba.so", &good, true)],
        ),
        base(&[("android:requiredSplitTypes", Text("base__abi"))], &[], &[("classes.dex", b"dex", true)]),
    ];
    assert_eq!(check(&apks, Some(&device(36, 16384))), Report::default());
}

#[test]
fn libraries_for_no_abi_the_device_runs() {
    let app = base(&[], &[], &[("lib/x86_64/liba.so", &elf(&[4096]), true)]);
    let r = check(std::slice::from_ref(&app), Some(&device(35, 16384)));
    assert_eq!(codes(&r), [(Code::NoMatchingAbi, WillFail, "base.apk")], "only that: no library of it runs there");
    assert_eq!(r.findings[0].message, "its native libraries are for x86_64 and the device runs arm64-v8a, armeabi-v7a");
    // A native bridge's ABIs are in the list, so its device runs them.
    let translated = DeviceFacts { abis: vec!["arm64-v8a".into(), "x86_64".into()], ..device(35, 4096) };
    assert_eq!(check(&[app], Some(&translated)).findings, []);
}

#[test]
fn an_abi_with_fewer_libraries_than_another() {
    let good = elf(&[16384]);
    let app = base(
        &[],
        &[],
        &[("lib/arm64-v8a/liba.so", &good, true), ("lib/armeabi-v7a/liba.so", b"x", true), ("lib/armeabi-v7a/libb.so", b"x", true)],
    );
    let r = check(std::slice::from_ref(&app), Some(&device(35, 4096)));
    assert_eq!(codes(&r), [(Code::AbiMissingLibraries, MayFail, "base.apk")]);
    assert_eq!(r.findings[0].libraries, ["libb.so"]);
    assert_eq!(r.beside_failure(), "", "it installs, so it isn't why an install failed");
    let arm32 = DeviceFacts { abis: vec!["armeabi-v7a".into()], ..device(35, 4096) };
    assert_eq!(check(&[app], Some(&arm32)).findings, [], "the ABI that has them all runs there");
}

#[test]
fn segments_aligned_for_4_kb_pages() {
    let app = base(&[], &[], &[("lib/arm64-v8a/liba.so", &elf(&[16384, 4096]), true), ("lib/arm64-v8a/libb.so", &elf(&[16384]), true)]);
    let run = |d: Option<DeviceFacts>| check(std::slice::from_ref(&app), d.as_ref());
    let r = run(Some(device(35, 16384)));
    assert_eq!(codes(&r), [(Code::ElfNot16kbAligned, WillFail, "base.apk")]);
    assert_eq!(r.findings[0].libraries, ["lib/arm64-v8a/liba.so"]);
    assert_eq!(codes(&run(Some(device(36, 16384))))[0].1, MayFail, "Android 16 has a compatibility mode");
    assert_eq!(codes(&run(None)), [(Code::ElfNot16kbAligned, MayFail, "base.apk")]);
    assert_eq!(run(Some(device(35, 4096))).findings, []);
    let silent = run(Some(DeviceFacts { page_size: None, ..device(35, 0) }));
    assert_eq!((codes(&silent)[0].1, silent.not_checked[0].check), (MayFail, Check::PageSize));
}

/// An app whose only library is stored `past` bytes past a 16 KB boundary.
fn stored(extract: Value<'_>, past: usize) -> Apk {
    let good = elf(&[16384]);
    let padded = |pad: usize| {
        let application: Element<'_> = ("application", &[("android:extractNativeLibs", extract)]);
        base(&[], &[application], &[("assets/pad", &vec![0; pad], false), ("lib/arm64-v8a/liba.so", &good, false)])
    };
    let at = |app: &Apk| app.libraries[0].stored_at.expect("stored") as usize % 16384;
    let app = padded((16384 + past - at(&padded(0))) % 16384);
    assert_eq!(at(&app), past);
    app
}

#[test]
fn libraries_loaded_from_inside_the_apk_start_on_a_page() {
    let run = |app: &Apk, d: Option<DeviceFacts>| check(std::slice::from_ref(app), d.as_ref());
    assert_eq!(run(&stored(Bool(false), 0), Some(device(35, 16384))), Report::default());
    let at_4k = stored(Bool(false), 4096);
    assert_eq!(codes(&run(&at_4k, Some(device(35, 16384)))), [(Code::ZipNot16kbAligned, WillFail, "base.apk")]);
    assert_eq!(codes(&run(&at_4k, None)), [(Code::ZipNot16kbAligned, MayFail, "base.apk")]);
    assert_eq!(run(&at_4k, Some(device(35, 4096))).findings, []);
    let off = stored(Bool(false), 100);
    assert_eq!(codes(&run(&off, Some(device(35, 4096)))), [(Code::ZipNotPageAligned, WillFail, "base.apk")], "on any device");
    // Copied out at install, it can be anywhere.
    assert_eq!(run(&stored(Bool(true), 100), Some(device(35, 16384))), Report::default());
    let unknown = run(&stored(Resource(0x7f01_0001), 100), Some(device(35, 16384)));
    assert_eq!((unknown.findings.len(), unknown.not_checked[0].check), (0, Check::PageSize));
}

#[test]
fn a_split_the_app_requires_is_missing() {
    let types = base(&[("android:requiredSplitTypes", Text("base__abi,base__density"))], &[], &[]);
    let abi = split("abi.apk", &[("split", Text("config.arm64_v8a")), ("android:splitTypes", Text("base__abi"))], &[]);
    let r = check(&[types.clone(), abi.clone()], Some(&device(35, 4096)));
    assert_eq!(codes(&r), [(Code::MissingSplit, WillFail, "base.apk")]);
    assert!(r.findings[0].message.contains("base__density") && !r.findings[0].message.contains("base__abi"), "{r:?}");
    assert!(r.beside_failure().starts_with("\napk_check: it requires splits of type base__density"), "{}", r.beside_failure());
    assert!(r.beside_failure().ends_with(" (missing_split, base.apk)"));
    assert_eq!(codes(&check(&[types.clone(), abi], Some(&device(30, 4096))))[0].1, MayFail, "Android 11 doesn't read the types");

    let flag = base(&[("android:isSplitRequired", Bool(true))], &[], &[]);
    assert_eq!(codes(&check(&[flag], None)), [(Code::MissingSplit, WillFail, "base.apk")]);
    let play: Element<'_> = ("meta-data", &[("android:name", Text("com.android.vending.splits.required")), ("android:value", Bool(true))]);
    let play = base(&[], &[("application", &[]), play], &[]);
    assert_eq!(codes(&check(&[play], None)), [(Code::MissingSplit, MayFail, "base.apk")]);

    // A file that can't be read may be the one.
    let mut unread = split("other.apk", &[("split", Text("x"))], &[]);
    unread.manifest = Err("damaged".into());
    let r = check(&[types, unread], None);
    assert_eq!(r.findings, []);
    assert_eq!((r.not_checked[1].check, r.not_checked[1].file.as_deref()), (Check::ApiLevel, None));
    assert_eq!((r.not_checked[0].check, r.not_checked[0].file.as_deref()), (Check::Splits, Some("other.apk")));
}

#[test]
fn splits_of_another_app_or_version() {
    let app = base(&[], &[], &[]);
    let named = |file: &str, package: &str, version: u32, name: &str| {
        let attrs = [("package", Text(package)), ("android:versionCode", Int(version)), ("split", Text(name))];
        parsed(file, &apk(&[("manifest", &attrs)], &[], Some(CERT)))
    };
    let ours = named("ours.apk", "com.example.app", 7, "ours");
    let r = check(&[app.clone(), ours.clone(), named("old.apk", "com.example.app", 6, "old"), named("b.apk", "com.b", 7, "b")], None);
    assert_eq!(codes(&r), [(Code::SplitVersionMismatch, WillFail, "old.apk"), (Code::SplitPackageMismatch, WillFail, "b.apk")]);
    let twice = named("again.apk", "com.example.app", 7, "ours");
    let r = check(&[app.clone(), ours.clone(), twice], None);
    assert_eq!(codes(&r), [(Code::DuplicateSplit, WillFail, "again.apk")]);
    assert_eq!(codes(&check(&[app.clone(), app], None)), [(Code::DuplicateSplit, WillFail, "base.apk")], "two bases");
    assert_eq!(codes(&check(&[ours], None)), [(Code::MissingBase, WillFail, "ours.apk")]);
}

#[test]
fn a_min_sdk_above_the_devices() {
    let app = base(&[], &[], &[]);
    let r = check(std::slice::from_ref(&app), Some(&device(23, 4096)));
    assert_eq!(codes(&r), [(Code::MinSdkTooHigh, WillFail, "base.apk")]);
    assert_eq!(r.findings[0].message, "its `minSdkVersion` is 24 and the device runs API 23");
    assert_eq!(check(&[app], Some(&device(24, 4096))), Report::default());
    let preview: Element<'_> = ("uses-sdk", &[("android:minSdkVersion", Text("Baklava"))]);
    let preview = parsed("base.apk", &apk(&[("manifest", &root(&[])), preview], &[], Some(CERT)));
    let r = check(&[preview], Some(&device(35, 4096)));
    assert_eq!((r.findings.len(), r.not_checked[0].check), (0, Check::ApiLevel));
}

#[test]
fn no_signature_or_another_signer() {
    let manifest: &[Element<'_>] = &[("manifest", &root(&[]))];
    let unsigned = parsed("base.apk", &apk(manifest, &[], None));
    assert_eq!(codes(&check(&[unsigned], None)), [(Code::Unsigned, WillFail, "base.apk")]);

    let app = base(&[], &[], &[]);
    let other = apk(&[("manifest", &root(&[("split", Text("x"))]))], &[], Some(b"another"));
    let r = check(&[app.clone(), parsed("x.apk", &other)], None);
    assert_eq!(codes(&r), [(Code::SplitSignerMismatch, WillFail, "x.apk")]);

    let on = |installed| DeviceFacts { installed, ..device(35, 4096) };
    let r = check(std::slice::from_ref(&app), Some(&on(Some(Ok(vec!["ab".repeat(32)])))));
    assert_eq!(codes(&r), [(Code::InstalledSignerMismatch, WillFail, "base.apk")]);
    let r = check(&[app], Some(&on(Some(Err("no reply".into())))));
    assert_eq!((r.findings.len(), r.not_checked[0].reason.as_str()), (0, "no reply"));
    // A v3 signature may prove its key was rotated from the installed one.
    let v3 = crate::apk_sign::testing::signed(&apk(manifest, &[], None), 0xf053_68c0, CERT);
    let r = check(&[parsed("base.apk", &v3)], Some(&on(Some(Ok(vec!["ab".repeat(32)])))));
    assert_eq!(codes(&r), [(Code::InstalledSignerMismatch, MayFail, "base.apk")]);
}

#[test]
fn damaged_files_are_said_and_never_panic() {
    assert!(read("x", &mut Cursor::new(b"PK"), 2).expect_err("no zip").contains("ZIP"));
    let good = elf(&[16384]);
    let files: &[(&str, &[u8], bool)] = &[("lib/arm64-v8a/liba.so", &good, false), ("lib/arm64-v8a/libb.so", b"text", true)];
    let whole = apk(&[("manifest", &root(&[("split", Text("x"))]))], files, Some(CERT));
    let app = parsed("a.apk", &whole);
    assert_eq!(app.unread, ["lib/arm64-v8a/libb.so: it isn't a 64-bit ELF library"]);
    for at in 0..whole.len() {
        for v in [0, 1, 0x7f, 0xff] {
            let mut bytes = whole.clone();
            bytes[at] = v;
            if let Ok(app) = read("a.apk", &mut Cursor::new(&bytes), bytes.len() as u64) {
                check(&[app], Some(&device(35, 16384)));
            }
        }
        // A file cut short, read as if it were whole.
        let _ = read("a.apk", &mut Cursor::new(&whole[..at]), whole.len() as u64);
    }
    // An ELF header that says its program headers are elsewhere, or endless.
    for (at, v) in [(32, 0xff), (39, 0xff), (57, 0xff), (54, 0)] {
        let mut bytes = good.clone();
        bytes[at] = v;
        assert!(load_alignment(&bytes).is_err(), "{at}");
    }
    assert_eq!(load_alignment(&elf(&[0, 1, 3])), Ok(None), "none of them is an alignment");
}

#[test]
fn a_devices_facts_from_its_shell() {
    let facts = DeviceFacts::from_output("abis=arm64-v8a,armeabi-v7a\r\napi=36\r\npage=16384\r\n");
    assert_eq!(facts, DeviceFacts { page_size: Some(16384), ..device(36, 0) });
    assert_eq!(DeviceFacts::from_output("abis=\napi=\npage=\n"), DeviceFacts::default());
}

/// #6015: the name is the base's, and one the manifest doesn't hold is said, never guessed.
#[test]
fn the_version_name_is_the_bases_and_a_resource_is_not_guessed() {
    let name = |apks: &[Apk]| subject(apks).expect("a manifest").1.version_name.clone();
    let not_read =
        |apks: &[Apk]| -> Vec<Skipped> { check(apks, None).not_checked.into_iter().filter(|s| s.check == Check::VersionName).collect() };

    let plain = [base(&[("android:versionName", Text("1.2.3"))], &[], &[])];
    assert_eq!((name(&plain), not_read(&plain)), (Some(Ok("1.2.3".into())), vec![]));
    let none = [base(&[], &[], &[])];
    assert_eq!((name(&none), not_read(&none)), (None, vec![]), "it has none, which is known");

    let resource = [base(&[("android:versionName", Resource(0x7f01_0001))], &[], &[])];
    assert!(matches!(name(&resource), Some(Err(_))));
    let said = not_read(&resource);
    assert_eq!((said.len(), said[0].file.as_deref()), (1, Some("base.apk")));
    assert!(said[0].reason.contains("versionName is a resource"), "{}", said[0].reason);
    assert_eq!(check(&resource, None).verdict(), "nothing_found", "it isn't a problem with the app");
    assert!(matches!(name(&[base(&[("android:versionName", Int(3))], &[], &[])]), Some(Err(_))));

    let set = [
        split("config.en.apk", &[("split", Text("config.en")), ("android:versionName", Resource(0x7f01_0001))], &[]),
        base(&[("android:versionName", Text("1.2.3"))], &[], &[]),
    ];
    assert_eq!((name(&set), not_read(&set)), (Some(Ok("1.2.3".into())), vec![]), "the base's, whatever comes first");
    assert_eq!(
        name(&set[..1]),
        Some(Err("its versionName is a resource, whose value the manifest doesn't hold")),
        "with no base, the first"
    );
}
