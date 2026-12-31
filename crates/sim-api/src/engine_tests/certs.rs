//! `simee-api-engine`'s `certs::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::certs::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_core::cert::{Cert, Store};
}

use sim_api_engine::certs::{Store, entry};
use serde_json::{Value, json};

use sim_android::testing::{FakeAdb, FakeEmulator, fake_adb, fake_emulator};

use crate::session::Session;
use crate::table::call;

/// `CN=Example Root CA, O=Example Org, C=US`, a CA (`subject_hash_old` 0297e8ef).
const ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";
const ROOT_SHA: &str = "f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0";
/// `CN=leaf.example`, not a CA.
const LEAF: &str = "-----BEGIN CERTIFICATE-----
MIIBgDCCASagAwIBAgIUfCWmW3OsgmMxCSCmu2DYAg9XoucwCgYIKoZIzj0EAwIw
FzEVMBMGA1UEAwwMbGVhZi5leGFtcGxlMB4XDTI2MTEyOTEyMjgyMloXDTI2MTIy
OTEyMjgyMlowFzEVMBMGA1UEAwwMbGVhZi5leGFtcGxlMFkwEwYHKoZIzj0CAQYI
KoZIzj0DAQcDQgAEQXW3kNlSJXHppdCS1JbhMvmGokTFlsVu36mQ0JmgGNXT4UtF
LCbZX6TGkpSNVJ9IiP/F91opAvXdgcVpSsseY6NQME4wHQYDVR0OBBYEFI+jf9oH
LEXCP78i+KYsDEgm3Bf3MB8GA1UdIwQYMBaAFI+jf9oHLEXCP78i+KYsDEgm3Bf3
MAwGA1UdEwEB/wQCMAAwCgYIKoZIzj0EAwIDSAAwRQIhAKE08T0Uepvp4PWfUTNm
7OJBknRpepCk//fc5SDrklLbAiB+r8w5wi5P/hfO8zeLpaRa/+lOSoHdSnivycxc
wpI3ow==
-----END CERTIFICATE-----
";

/// A session with one google_apis AVD, `avd`, running under a fake emu and adb.
fn session(tag: &str, avd: &str) -> (Session, sim_core::scratch::Scratch, FakeAdb, FakeEmulator) {
    let root = sim_core::scratch::Scratch::short(&format!("sa-certs-{tag}"));
    let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
    std::fs::create_dir_all(&image).expect("image dir");
    std::fs::write(image.join("system.img"), b"s").expect("system.img");
    std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
    let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
    android.running_dir = Some(root.join("running"));
    android.create(avd, "system-images;android-36;google_apis;x86_64", None).expect("create");
    let adb = fake_adb(&android);
    let emulator = fake_emulator(&android, avd);
    (Session::with_android(android), root, adb, emulator)
}

fn run(s: &mut Session, avd: &str, method: &str, mut p: Value) -> Result<Value, String> {
    p["device"] = json!(avd);
    p["platform"] = json!("android");
    call(s, method, &p)
}

/// A certificate call is read before the device is reached, on both platforms, and every form
/// of a good one (either scope, the PEM or its base64 DER) passes what an unpark waits on.
#[test]
fn install_and_remove_are_read_by_their_parameters_alone() {
    use crate::refuse_early::refuse;
    use sim_core::platform::Platform;
    let both = |method: &str, p: Value| (refuse(Platform::Android, method, &p), refuse(Platform::Ios, method, &p));
    for p in [json!({"pem": ROOT}), json!({"pem": ROOT, "scope": "user"})] {
        assert_eq!(both("cert_install", p.clone()), (Ok(()), Ok(())), "{p}");
    }
    assert_eq!(both("cert_install", json!({"pem": ROOT, "scope": "system"})).0, Ok(()), "Android's own default");
    let ios = both("cert_install", json!({"pem": ROOT, "scope": "system"})).1.expect_err("a system root is the runtime's");
    assert!(ios.contains("system roots come with it"), "{ios}");
    let (android, ios) = both("cert_install", json!({"pem": ROOT, "scope": "moon"}));
    assert_eq!(android, Err("unknown scope `moon` (system, user)".to_owned()));
    assert_eq!(ios, android);
    let (android, ios) = both("cert_install", json!({"pem": LEAF}));
    assert!(android.expect_err("a leaf").contains("isn't a CA certificate"));
    assert!(ios.expect_err("a leaf").contains("isn't a CA certificate"));
}

/// The image's own CA lists as system and can't be removed; a CA installed system-wide lists
/// as added (and simee's tmpfs as on), one installed for users lists as user, and each comes
/// out again by its fingerprint in any spelling.
#[test]
fn android_lists_installs_and_removes_cas() {
    let (mut s, _root, adb, _emulator) = session("certs", "certphone");
    let leaf_der = sim_core::cert::Cert::parse(LEAF.as_bytes()).expect("leaf").der;
    adb.ca_file("ca.img", "de2cfb10.0", &leaf_der);
    let listed = run(&mut s, "certphone", "certs", json!({})).expect("certs");
    assert_eq!((listed["platform"].clone(), listed["system"].clone(), listed["user"].clone()), (json!("android"), json!(1), json!(0)));
    let image = &listed["certs"][0];
    assert_eq!(
        (image["label"].clone(), image["removable"].clone(), image["added"].clone()),
        (json!("leaf.example"), json!(false), json!(false))
    );
    assert_eq!(listed["overlay"], json!(false));
    assert_eq!(listed["inspection_ca"]["trusted"], json!(false));

    let leaf_sha = image["sha256"].as_str().expect("sha").to_owned();
    let err = run(&mut s, "certphone", "cert_remove", json!({"fingerprint": leaf_sha})).expect_err("an image CA");
    assert!(err.contains("system image's own CAs"), "{err}");
    assert!(run(&mut s, "certphone", "cert_install", json!({"pem": LEAF})).expect_err("not a CA").contains("isn't a CA"));

    let got = run(&mut s, "certphone", "cert_install", json!({"pem": ROOT})).expect("install");
    assert_eq!(
        (got["store"].clone(), got["file"].clone(), got["already"].clone()),
        (json!("system"), json!("0297e8ef.0"), json!(false))
    );
    let again = run(&mut s, "certphone", "cert_install", json!({"pem": ROOT, "scope": "system"})).expect("again");
    assert_eq!(again["already"], json!(true), "already trusted: nothing changes");
    let listed = run(&mut s, "certphone", "certs", json!({})).expect("certs");
    assert_eq!((listed["system"].clone(), listed["overlay"].clone()), (json!(2), json!(true)), "{listed}");
    let added = listed["certs"].as_array().expect("certs").iter().find(|c| c["sha256"] == ROOT_SHA).expect("listed");
    assert_eq!((added["added"].clone(), added["removable"].clone(), added["is_ca"].clone()), (json!(true), json!(true), json!(true)));
    assert_eq!(added["expires"], json!("2036-11-26"));

    run(&mut s, "certphone", "cert_install", json!({"pem": ROOT, "scope": "user"})).expect("user");
    let listed = run(&mut s, "certphone", "certs", json!({})).expect("certs");
    assert_eq!(listed["user"], json!(1));
    assert_eq!(listed["certs"][0]["store"], json!("user"), "user CAs first");

    let colons =
        ROOT_SHA.to_uppercase().as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(":");
    let gone = run(&mut s, "certphone", "cert_remove", json!({"fingerprint": colons})).expect("remove");
    assert_eq!(gone["removed"].as_array().map(Vec::len), Some(2), "both copies: {gone}");
    let listed = run(&mut s, "certphone", "certs", json!({})).expect("certs");
    assert_eq!((listed["system"].clone(), listed["user"].clone(), listed["overlay"].clone()), (json!(1), json!(0), json!(false)));
    assert!(run(&mut s, "certphone", "cert_remove", json!({"fingerprint": ROOT_SHA})).expect_err("gone").contains("no CA"));
    assert!(run(&mut s, "certphone", "cert_remove", json!({"fingerprint": "abc"})).expect_err("bad").contains("16 to 64 hex"));
    assert!(
        run(&mut s, "certphone", "cert_install", json!({"pem": ROOT, "scope": "both"})).expect_err("scope").contains("unknown scope")
    );
}

/// #1812: on API 34+ with `system.certs.enabled` (what a CA declared through the image sets),
/// Conscrypt reads `/system/etc/security/cacerts`, so `certs` lists that store, with the
/// declared CA marked, not the APEX store. Without the option it is still the APEX store.
#[test]
fn android_lists_the_store_conscrypt_reads_and_marks_an_image_ca() {
    let (mut s, root, adb, _emulator) = session("certs-image", "certimage");
    let leaf_der = sim_core::cert::Cert::parse(LEAF.as_bytes()).expect("leaf").der;
    let root_der = sim_core::cert::Cert::parse(ROOT.as_bytes()).expect("root").der;
    // The APEX store has only the leaf; the image's system store has it and the declared CA.
    adb.ca_file("ca.apex", "de2cfb10.0", &leaf_der);
    adb.ca_file("ca.img", "de2cfb10.0", &leaf_der);
    adb.ca_file("ca.img", "0297e8ef.0", &root_der);
    emu_avd::system_ca::declare(&root.join("avd/certimage.avd"), ROOT).expect("declare");

    // As shipped (no option): the APEX store, and a note that the declared CA isn't trusted yet.
    let listed = run(&mut s, "certimage", "certs", json!({})).expect("certs");
    assert_eq!((listed["system_store"].clone(), listed["system"].clone()), (json!("/apex/com.android.conscrypt/cacerts"), json!(1)));
    let notes = listed["notes"].to_string();
    assert!(notes.contains("Example Root CA") && notes.contains("next boot") && notes.contains("system-ca"), "{notes}");

    // After the guest booted with simee-ca.rc: what #1812's device printed.
    adb.put("extra-opts", b"  -Dsystem.certs.enabled=true");
    let listed = run(&mut s, "certimage", "certs", json!({})).expect("certs");
    assert_eq!(
        (listed["system_store"].clone(), listed["system"].clone()),
        (json!("/system/etc/security/cacerts"), json!(2)),
        "{listed}"
    );
    let row = listed["certs"].as_array().expect("certs").iter().find(|c| c["sha256"] == ROOT_SHA).expect("the image CA is listed");
    assert_eq!(
        (row["store"].clone(), row["declared"].clone(), row["removable"].clone(), row["simee"].clone()),
        (json!("system"), json!(true), json!(false), json!(false))
    );
    let other = listed["certs"].as_array().expect("certs").iter().find(|c| c["sha256"] != ROOT_SHA).expect("the leaf");
    assert_eq!(other["declared"], json!(false));
    assert!(listed["notes"].to_string().contains("because simee declared it"), "{listed}");
}

/// The host's simee CA on the device is marked, and the listing says it is trusted.
/// The start `certs` prints removes a CA (a start that fits two is refused in `sim_core::cert::resolve`'s test).
#[test]
fn android_removes_by_the_start_certs_prints() {
    let (mut s, _root, _adb, _emulator) = session("certsprefix", "prefixphone");
    run(&mut s, "prefixphone", "cert_install", json!({"pem": ROOT})).expect("install");
    let short = &ROOT_SHA[..16];
    let gone = run(&mut s, "prefixphone", "cert_remove", json!({"fingerprint": short})).expect("by prefix");
    assert_eq!(gone["sha256"], json!(ROOT_SHA));
    let err = run(&mut s, "prefixphone", "cert_remove", json!({"fingerprint": &ROOT_SHA[..15]})).expect_err("too short");
    assert!(err.contains("16 to 64 hex digits"), "{err}");
    assert!(run(&mut s, "prefixphone", "cert_remove", json!({"fingerprint": short})).expect_err("gone").contains("no CA"));
}

/// iOS rows carry the Android rows' fields: `added` is known there (the trust store's rows),
/// `file` and `disabled` are null.
#[test]
fn a_row_has_the_same_fields_on_both_platforms() {
    let root = sim_core::cert::Cert::parse(ROOT.as_bytes()).expect("root");
    let user = entry(&root, Store::User, true, &[], 0);
    let system = entry(&root, Store::System, false, &[], 0);
    let shape = |v: &Value| (v["added"].clone(), v["removable"].clone(), v["file"].clone(), v["disabled"].clone());
    assert_eq!(shape(&user), (json!(true), json!(true), Value::Null, Value::Null));
    assert_eq!(shape(&system), (json!(false), json!(false), Value::Null, Value::Null));
    let keys = |v: &Value| v.as_object().expect("row").keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&user), keys(&system));
}

#[test]
fn android_says_whether_the_inspection_ca_is_trusted() {
    let (mut s, _root, _adb, _emulator) = session("certs-simee", "certsimee");
    let key = "android:certsimee";
    let rec = crate::inspect::Record {
        platform: "android".into(),
        device: "certsimee".into(),
        pid: 1,
        ca_sha256: vec![ROOT_SHA.into()],
        ..Default::default()
    };
    crate::inspect::write_record(key, &rec).expect("record");
    run(&mut s, "certsimee", "cert_install", json!({"pem": ROOT})).expect("install");
    let listed = run(&mut s, "certsimee", "certs", json!({})).expect("certs");
    assert_eq!(listed["inspection_ca"]["trusted"], json!(true), "{listed}");
    assert!(listed["inspection_ca"]["known_sha256"].as_array().is_some_and(|v| v.contains(&json!(ROOT_SHA))));
    assert_eq!(listed["certs"][0]["simee"], json!(true));
    crate::inspect::remove_record(key);
}

/// Without su the system store still lists, the user store says why it doesn't, and nothing
/// is installed.
#[test]
fn android_without_root_lists_system_cas_and_installs_nothing() {
    let (mut s, _root, adb, _emulator) = session("certs-noroot", "certnoroot");
    adb.no_root();
    let listed = run(&mut s, "certnoroot", "certs", json!({})).expect("certs");
    assert!(listed["notes"][0].as_str().is_some_and(|n| n.contains("no su")), "{listed}");
    assert!(
        run(&mut s, "certnoroot", "cert_install", json!({"pem": ROOT, "scope": "user"})).expect_err("no su").contains("google_apis")
    );
    assert!(run(&mut s, "certnoroot", "cert_install", json!({"pem": ROOT})).expect_err("no su").contains("google_apis"));
    assert!(!adb.ca_trusted());
}

/// Android's stores are its trust: `trusted` follows `present`. iOS's trust store keeps trust
/// settings simee doesn't read, so it says only that the CA is there.
#[test]
fn a_listing_says_trusted_only_where_a_store_means_trust() {
    let simee = vec!["ab".to_owned()];
    let row = json!({"sha256": "ab", "label": "simee", "store": "user", "removable": true, "simee": true});
    let android = sim_api_engine::certs::listing("android", vec![row.clone()], &simee, Vec::new(), true);
    assert_eq!((android["inspection_ca"]["present"].clone(), android["inspection_ca"]["trusted"].clone()), (json!(true), json!(true)));
    let ios = sim_api_engine::certs::listing("ios", vec![row], &simee, Vec::new(), false);
    assert_eq!((ios["inspection_ca"]["present"].clone(), ios["inspection_ca"]["trusted"].clone()), (json!(true), Value::Null));
    let none = sim_api_engine::certs::listing("android", Vec::new(), &simee, Vec::new(), true);
    assert_eq!(none["inspection_ca"]["trusted"], json!(false));
}

/// Removing simee's CA warns only while this process inspects the device: a record alone (an
/// inspection that ended or crashed) or another CA says nothing.
#[test]
fn removing_the_inspection_ca_warns_only_while_inspecting() {
    let key = "android:certnote";
    let rec = crate::inspect::Record {
        platform: "android".into(),
        device: "certnote".into(),
        pid: 1,
        ca_sha256: vec![ROOT_SHA.into()],
        ..Default::default()
    };
    crate::inspect::write_record(key, &rec).expect("record");
    assert_eq!(sim_api_engine::certs::inspection_note(key, ROOT_SHA), None, "not inspecting");
    #[cfg(feature = "inspect")]
    {
        let dir = crate::private_state_dir("certnote").expect("a private dir for the test");
        let px = sim_netshape::proxy::Proxy::start(dir.path().join("p.conf")).expect("proxy");
        crate::inspect::with_proxies(|m| m.insert(key.into(), px));
        crate::inspect::start(key, crate::inspect::ca().expect("ca"), 1024).expect("inspect");
        assert!(sim_api_engine::certs::inspection_note(key, &ROOT_SHA.to_uppercase()).is_some_and(|n| n.contains("inspection is still on")));
        assert_eq!(sim_api_engine::certs::inspection_note(key, &"0".repeat(64)), None, "another CA");
        crate::inspect::with_proxies(|m| m.remove(key));
    }
    crate::inspect::remove_record(key);
}

#[test]
fn a_pem_or_base64_der_is_taken() {
    let der = sim_core::cert::Cert::parse(ROOT.as_bytes()).expect("root").der;
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&der);
    assert_eq!(sim_api_engine::certs::given(&json!({"pem": b64})).expect("der").sha256, ROOT_SHA);
    assert_eq!(sim_api_engine::certs::given(&json!({"pem": ROOT})).expect("pem").sha256, ROOT_SHA);
    assert!(sim_api_engine::certs::given(&json!({"pem": "nope"})).expect_err("junk").contains("not a certificate"));
    assert!(sim_api_engine::certs::given(&json!({})).is_err());
}

/// A fresh directory for one `inspect_ca` test, standing in for the state directory's `inspect/`.
/// Removed when it drops, so a panicking test leaves nothing behind (#2754).
fn ca_dir(tag: &str) -> crate::PrivateStateDir {
    let dir = crate::private_state_dir(&format!("inspect-ca-report-{tag}")).expect("a private dir for the test");
    std::fs::create_dir_all(dir.path().join("devices")).expect("devices dir");
    dir
}

fn record(platform: &str, device: &str, pid: u32, shas: &[&str], port: Option<u16>) -> crate::inspect::Record {
    crate::inspect::Record {
        platform: platform.into(),
        device: device.into(),
        pid,
        since_ms: 1_700_000_000_000,
        ca_sha256: shas.iter().map(|s| (*s).to_owned()).collect(),
        proxy_port: port,
        ..Default::default()
    }
}

/// Before any inspection the host has no CA and no device was given one: the report says
/// how one is made, and makes none.
#[test]
fn inspect_ca_before_any_inspection_makes_nothing() {
    let dir = ca_dir("none");
    let dir = dir.path();
    let r = sim_api_engine::certs::report_in(dir, 0, |_| true);
    assert_eq!(r["ca"], Value::Null, "{r}");
    assert_eq!(r["devices"], json!([]));
    assert!(r["note"].as_str().is_some_and(|n| n.contains("network_inspect")), "{r}");
    assert!(!dir.join("ca.pem").exists(), "a report never makes the CA");
}

/// The CA on disk (never its key) and each device inspection's records name, in order: on
/// while the simee process that turned it on lives, stale after, and whether it was given
/// this CA or an older one. Staged certificates and half-written records aren't devices.
#[test]
fn inspect_ca_lists_the_ca_and_the_devices_given_it() {
    let dir = ca_dir("some");
    let dir = dir.path();
    std::fs::write(dir.join("ca.pem"), ROOT).expect("ca.pem");
    let devices = dir.join("devices");
    let write = |name: &str, r: &crate::inspect::Record| {
        std::fs::write(devices.join(name), serde_json::to_string(r).expect("json")).expect("record");
    };
    write("android_pixel.json", &record("android", "pixel", 7, &[ROOT_SHA], Some(50123)));
    write("ABCD.json", &record("ios", "ABCD", 8, &["00".repeat(32).as_str()], None));
    std::fs::write(devices.join("ABCD.8.pem"), ROOT).expect("staged pem");
    std::fs::write(devices.join("android_x.json.9.tmp"), "{").expect("tmp");
    std::fs::write(devices.join("broken.json"), "{").expect("broken");
    let r = sim_api_engine::certs::report_in(dir, 0, |rec| rec.pid == 7);
    let ca = &r["ca"];
    assert_eq!(ca["sha256"], json!(ROOT_SHA), "{r}");
    assert_eq!(ca["label"], json!("Example Root CA"));
    assert_eq!(ca["expired"], json!(false));
    assert_eq!(ca["certificate"], json!(dir.join("ca.pem")));
    assert!(ca.get("key").is_none(), "never the key");
    assert_eq!(r["note"], Value::Null);
    let got: Vec<(Value, Value, Value, Value, Value)> = r["devices"]
        .as_array()
        .expect("devices")
        .iter()
        .map(|d| (d["platform"].clone(), d["device"].clone(), d["inspecting"].clone(), d["current"].clone(), d["proxy_port"].clone()))
        .collect();
    assert_eq!(
        got,
        [
            (json!("android"), json!("pixel"), json!(true), json!(true), json!(50123)),
            (json!("ios"), json!("ABCD"), json!(false), json!(false), Value::Null),
        ]
    );
}

/// `inspect_ca` names no device: it answers with none booted, on any host.
#[test]
fn inspect_ca_needs_no_device() {
    let r = call(&mut Session::default(), "inspect_ca", &json!({})).expect("inspect_ca");
    assert!(r.get("ca").is_some() && r["devices"].is_array(), "{r}");
}

/// Each method works on both platforms.
#[test]
fn the_methods_are_on_both_platforms() {
    let ours = |m: &&str| sim_api_engine::certs::METHODS.contains(m) || *m == sim_api_engine::certs::HOST_METHOD;
    for (method, ..) in crate::METHODS.iter().filter(|(m, ..)| ours(m)) {
        assert_eq!(crate::platforms(method), &sim_core::platform::Platform::ALL, "{method}");
    }
    assert_eq!(crate::METHODS.iter().filter(|(m, ..)| ours(m)).count(), 4);
}
