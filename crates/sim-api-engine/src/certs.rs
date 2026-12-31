//! A device's trusted certificate authorities (#685): `certs` lists them, `cert_install` adds a
//! PEM CA and `cert_remove` takes one away by its SHA-256, on both platforms. What a certificate
//! says is read by `sim_core::cert`; this module shapes the results both platforms share and runs
//! Android's (over adb, `sim_android::certs` and `sim_android::inspect`). iOS's are in `ios.rs`.
//!
//! **Which CAs can be removed.** Only what was added to the device: Android's user store, the
//! system-store files simee added (its tmpfs, which HTTPS inspection shares), iOS's trust store.
//! The CAs an image or runtime ships are listed and never removed.
//!
//! **simee's inspection CA.** Every listing says whether the device trusts this host's simee CA
//! (`inspection_ca.trusted`), and marks it (and any older simee CA the device's inspection record
//! lists) `simee: true`. The CA is read from simee's state directory, never made here.

use serde_json::{Value, json};
use sim_android::{Android, Device};
pub use sim_core::cert::{Cert, Store};

/// The methods.
pub const METHODS: &[&str] = &["certs", "cert_install", "cert_remove"];

/// The host's method: simee's inspection CA and the devices given it, with no device named (#1372).
pub const HOST_METHOD: &str = "inspect_ca";

/// `inspect_ca`: this host's simee CA as it is on disk, and the devices inspection's records say
/// were given a simee CA. Reads only: the CA is made by `network_inspect`, never here.
pub fn host_report() -> Result<Value, String> {
    Ok(report_in(&crate::inspect::dir()?, now(), crate::inspect::record_alive))
}

/// The report over the inspect directory `dir`; `live` says whether a record's simee process is
/// still the one inspecting.
pub fn report_in(dir: &std::path::Path, now: i64, live: impl Fn(&crate::inspect::Record) -> bool) -> Value {
    let file = dir.join("ca.pem");
    let ca = std::fs::read(&file).ok().and_then(|pem| Cert::parse(&pem).ok());
    // A record is `<key>.json`; staged certificates (`.pem`) and half-written records (`.tmp`) aren't.
    let mut records: Vec<crate::inspect::Record> = std::fs::read_dir(dir.join("devices"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok())
        .collect();
    records.sort_by(|a, b| (&a.platform, &a.device).cmp(&(&b.platform, &b.device)));
    let devices: Vec<Value> = records
        .iter()
        .map(|r| {
            json!({
                "platform": r.platform,
                "device": r.device,
                "inspecting": live(r),
                "pid": r.pid,
                "since_ms": r.since_ms,
                "proxy_port": r.proxy_port,
                "ca_sha256": r.ca_sha256,
                "current": ca.as_ref().is_some_and(|c| r.ca_sha256.iter().any(|s| s.eq_ignore_ascii_case(&c.sha256))),
            })
        })
        .collect();
    let mut out = json!({
        "ca": ca.as_ref().map(|c| json!({
            "label": c.label(),
            "subject": c.subject,
            "issuer": c.issuer,
            "sha256": c.sha256,
            "not_before": c.not_before,
            "not_after": c.not_after,
            "expires": c.expires(),
            "expired": c.expired(now),
            "certificate": file,
        })),
        "directory": dir,
        "devices": devices,
    });
    if ca.is_none() {
        out["note"] = "no simee inspection CA on this host yet: network_inspect {on: true} on a device makes one".into();
    }
    out
}

/// Why an Android app may ignore a CA in the user store.
const USER_NOTE: &str = "apps targeting API 24 and later trust user CAs only when their network security config says \
                         <certificates src=\"user\"/>; use scope system for every app";

/// What `cert_install` was given: the certificate in `pem` (PEM text or base64 DER), which must
/// be a CA.
pub fn given(p: &Value) -> Result<Cert, String> {
    let text = crate::params::need_str(p, "pem")?;
    let cert = Cert::parse_text(text)?;
    if !cert.is_ca {
        return Err(format!(
            "`{}` isn't a CA certificate (its basic constraints say it can't sign others): a device never uses it as a root",
            cert.label()
        ));
    }
    Ok(cert)
}

/// The scope `cert_install` asks for: `system` or `user`, else `default`.
pub fn scope(p: &Value, default: Store) -> Result<Store, String> {
    match crate::params::str_param(p, "scope") {
        None => Ok(default),
        Some("system") => Ok(Store::System),
        Some("user") => Ok(Store::User),
        Some(other) => Err(format!("unknown scope `{other}` (system, user)")),
    }
}

/// The SHA-256s of simee's inspection CAs this device may trust: what its inspection record
/// (under `key`) lists, and the CA in simee's state directory now.
pub fn simee_shas(key: &str) -> Vec<String> {
    let mut v = crate::inspect::read_record(key).map(|r| r.ca_sha256).unwrap_or_default();
    if let Some(c) = host_ca()
        && !v.contains(&c.sha256)
    {
        v.push(c.sha256);
    }
    v
}

/// The host's simee CA as it is on disk, if one was made.
fn host_ca() -> Option<Cert> {
    let dir = crate::inspect::dir().ok()?;
    let pem = std::fs::read(dir.join("ca.pem")).ok()?;
    Cert::parse(&pem).ok()
}

/// One listed CA. `file` is its Android store file name.
pub fn entry(c: &Cert, store: Store, removable: bool, simee: &[String], now: i64) -> Value {
    json!({
        "sha256": c.sha256,
        "label": c.label(),
        "subject": c.subject,
        "issuer": c.issuer,
        "not_before": c.not_before,
        "not_after": c.not_after,
        "expires": c.expires(),
        "expired": c.expired(now),
        "is_ca": c.is_ca,
        "store": store.as_str(),
        "removable": removable,
        // Whether the CA was added to the device; Android's system rows (which know) overwrite
        // these with what the store says.
        "added": removable,
        "file": null,
        "disabled": null,
        // Whether simee declared it for the AVD's image (Android on emu, #713); null on iOS.
        "declared": null,
        "simee": simee.iter().any(|s| s.eq_ignore_ascii_case(&c.sha256)),
    })
}

/// A listing's result: its entries in order (user first, then what was added to the system
/// store, then the rest, each by label), how many each store has, and what it says of the
/// host's inspection CA: `present` (one of its certificates is in the device's stores) and,
/// where being in a store means trust (`trust_read`: Android's stores), `trusted`. iOS keeps
/// trust settings per root that simee doesn't read, so there `trusted` is null.
pub fn listing(platform: &str, mut certs: Vec<Value>, simee: &[String], notes: Vec<String>, trust_read: bool) -> Value {
    let rank = |v: &Value| (v["store"] != "user", v["removable"] != true, v["label"].as_str().unwrap_or("").to_lowercase());
    certs.sort_by_key(rank);
    let count = |store: &str| certs.iter().filter(|c| c["store"] == store).count();
    let present = certs.iter().any(|c| c["simee"] == true);
    let ca = host_ca();
    let inspection = json!({
        "present": present,
        "trusted": trust_read.then_some(present),
        "sha256": ca.as_ref().map(|c| c.sha256.clone()),
        "subject": ca.as_ref().map(|c| c.subject.clone()),
        "expires": ca.as_ref().map(Cert::expires),
        "known_sha256": simee,
    });
    json!({
        "platform": platform,
        "system": count("system"),
        "user": count("user"),
        "certs": certs,
        "inspection_ca": inspection,
        "notes": notes,
    })
}

/// What `cert_remove` adds when the CA it removed (`sha`) is simee's inspection CA and the device
/// (its inspection key: an iOS UDID, `android:<avd>`) is being inspected by this process.
pub fn inspection_note(key: &str, sha: &str) -> Option<&'static str> {
    (simee_shas(key).iter().any(|s| s.eq_ignore_ascii_case(sha)) && crate::inspect::state(key).0).then_some(
        "this was simee's inspection CA and inspection is still on: the device no longer trusts it, so its HTTPS fails or \
         passes through until network_inspect is turned off and on again",
    )
}

/// Unix seconds now.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// What an Android certificate call reads from its parameters.
pub enum AndroidRequest {
    Certs,
    Install(Cert, Store),
    /// The fingerprint to remove, as given.
    Remove(String),
}

/// An Android certificate call's parameters, checked before anything reaches the device
/// ([`crate::android::EARLY`] reads them too).
pub fn android_request(method: &str, p: &Value) -> Result<AndroidRequest, String> {
    crate::backend::refuse_on_bypass(method, p, "on Android")?;
    match method {
        "cert_install" => Ok(AndroidRequest::Install(given(p)?, scope(p, Store::System)?)),
        "cert_remove" => removal(p).map(AndroidRequest::Remove),
        "certs" => Ok(AndroidRequest::Certs),
        other => Err(format!("`{other}` isn't implemented for Android devices")),
    }
}

/// The SHA-256 (or prefix of one) `cert_remove` names.
pub fn removal(p: &Value) -> Result<String, String> {
    sim_core::cert::fingerprint(crate::params::need_str(p, "fingerprint")?)
}

/// What iOS `cert_install` installs: a CA for the user store, the only one a simulator has.
pub fn ios_install(p: &Value) -> Result<Cert, String> {
    let cert = given(p)?;
    if scope(p, Store::User)? == Store::System {
        return Err(
            "an iOS runtime's system roots come with it: an added root goes in the device's trust store (scope user, iOS's default)".into(),
        );
    }
    Ok(cert)
}

/// The Android methods.
pub fn android(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let request = android_request(method, p)?;
    let key = format!("android:{}", d.info.udid);
    let adb = d.adb(android)?;
    match request {
        AndroidRequest::Certs => {
            let l = adb.ca_listing()?;
            let simee = simee_shas(&key);
            let now = now();
            let mut notes = Vec::new();
            // The CAs declared for the AVD's image (`<avd>/simee/system-ca/`, #713, #1812).
            let declared: Vec<Cert> = d.avd.as_ref().map(|a| emu_avd::system_ca::declared(&a.dir).0).unwrap_or_default();
            let is_declared = |c: &Cert| declared.iter().any(|x| x.sha256.eq_ignore_ascii_case(&c.sha256));
            let mut unreadable = 0;
            let certs: Vec<Value> = l
                .files
                .iter()
                .filter_map(|f| {
                    let Ok(c) = Cert::parse(&f.bytes) else {
                        unreadable += 1;
                        return None;
                    };
                    let added = f.store == Store::User || l.added.contains(&f.name);
                    let mut v = entry(&c, f.store, added, &simee, now);
                    v["file"] = json!(f.name);
                    if f.store == Store::System {
                        v["disabled"] = json!(l.disabled.contains(&f.name));
                    }
                    v["declared"] = json!(f.store == Store::System && is_declared(&c));
                    Some(v)
                })
                .collect();
            if let Some(avd) = d.avd.as_ref() {
                notes.extend(declared_notes(&declared, &certs, &emu_avd::system_ca::dir(&avd.dir), &l.system_dir));
            }
            if !l.root {
                notes.push("the user store is root's and this image has no su (a google_play image): only system CAs are listed".into());
            }
            if unreadable > 0 {
                notes.push(format!("{unreadable} store file(s) didn't read as a certificate"));
            }
            notes.push(USER_NOTE.into());
            let mut out = listing("android", certs, &simee, notes, true);
            out["system_store"] = json!(l.system_dir);
            out["overlay"] = json!(l.overlay);
            Ok(out)
        }
        AndroidRequest::Install(cert, store) => {
            let l = adb.ca_listing()?;
            if store == Store::User && !l.root {
                return Err("the user store is root's and this image has no su: installing a CA needs a google_apis system image".into());
            }
            let existing: Vec<(String, String)> = l
                .files
                .iter()
                .filter(|f| f.store == store)
                .filter_map(|f| Cert::parse(&f.bytes).ok().map(|c| (f.name.clone(), c.sha256)))
                .collect();
            let (name, already) = sim_core::cert::store_name(&cert.subject_hash_old(), &cert.sha256, &existing);
            if !already {
                match store {
                    Store::System => adb.trust_ca(&name, &cert.pem())?,
                    Store::User => adb.trust_user_ca(&name, &cert.pem())?,
                }
            }
            // Inspection may have written this name (or recorded it before cert_remove took the
            // file away and this reused it): it is cert_install's now, so inspection off leaves
            // it (#873).
            crate::inspect::disown_android(&key, store, &name);
            let note = match store {
                Store::System => "every app trusts it until the device reboots (a tmpfs over the system store)",
                Store::User => USER_NOTE,
            };
            Ok(json!({"installed": true, "already": already, "sha256": cert.sha256, "label": cert.label(), "subject": cert.subject,
                "store": store.as_str(), "file": name, "note": note}))
        }
        AndroidRequest::Remove(given) => {
            let l = adb.ca_listing()?;
            let parsed: Vec<(&sim_android::certs::StoreFile, Cert)> =
                l.files.iter().filter_map(|f| Cert::parse(&f.bytes).ok().map(|c| (f, c))).collect();
            let Some(sha) = sim_core::cert::resolve(&given, parsed.iter().map(|(_, c)| c.sha256.as_str()))? else {
                return Err(format!("no CA with SHA-256 {given} on this device{}: `certs` lists them", root_note(l.root)));
            };
            let matches: Vec<&(&sim_android::certs::StoreFile, Cert)> =
                parsed.iter().filter(|(_, c)| c.sha256.eq_ignore_ascii_case(&sha)).collect();
            let (_, cert) = matches[0];
            let removable: Vec<&sim_android::certs::StoreFile> =
                matches.iter().map(|(f, _)| *f).filter(|f| f.store == Store::User || l.added.contains(&f.name)).collect();
            if removable.is_empty() {
                return Err(format!(
                    "`{}` is one of the system image's own CAs: simee removes only CAs added to the device (cert_install, Settings, HTTPS inspection)",
                    cert.label()
                ));
            }
            let mut removed = Vec::new();
            let mut notes = Vec::new();
            for f in removable {
                match f.store {
                    // Another tool's mount over the store stays (#1837): the answer says so.
                    Store::System => notes.extend(adb.distrust_ca(&f.name)?.map(str::to_owned)),
                    Store::User => adb.distrust_user_ca(&f.name)?,
                }
                removed.push(json!({"store": f.store.as_str(), "file": f.name}));
            }
            let mut out = json!({"removed": removed, "sha256": sha, "label": cert.label(), "subject": cert.subject});
            notes.extend(inspection_note(&key, &sha).map(|n| n.to_string()));
            if !notes.is_empty() {
                out["note"] = json!(notes.join("; "));
            }
            Ok(out)
        }
    }
}

/// What `certs` says of the CAs declared for the AVD's image (in `dir`): which the listed rows
/// (`certs`, from the store `store`) hold, and which aren't trusted yet (the guest booted before
/// the declaration, or isn't on emu).
fn declared_notes(declared: &[Cert], certs: &[Value], dir: &std::path::Path, store: &str) -> Vec<String> {
    let listed =
        |c: &Cert| certs.iter().any(|v| v["declared"] == true && v["sha256"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&c.sha256)));
    let mut notes = Vec::new();
    for c in declared {
        let file = dir.join(sim_core::ca_image::declared_name(&c.sha256));
        if listed(c) {
            notes.push(format!(
                "`{}` is in the image's system store because simee declared it ({}): listed with declared: true",
                c.label(),
                file.display()
            ));
        } else {
            notes.push(format!(
                "`{}` is declared for the image ({}) but isn't in {store}, the store apps read now: it is trusted from the guest's next boot under emu",
                c.label(),
                file.display()
            ));
        }
    }
    notes
}

/// Where a CA might be that a listing couldn't see.
fn root_note(root: bool) -> &'static str {
    if root { "" } else { " (the user store wasn't read: this image has no su)" }
}
