//! `apk_check` (#5474): the files `install` would take, read on the host and compared with each
//! other and, when a device is named, with that device. The checks are `sim_core::apk_check`'s; this is
//! the method around them, its reads of the device over the adb `install` uses, and what a refused
//! `install` adds to its error ([`beside`]).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_core::apk_check::{self as core, Apk, DeviceFacts, Report};

/// The files the call names, each an `.apk`.
pub(crate) fn files(p: &Value) -> Result<Vec<PathBuf>, String> {
    let files = crate::install_guard::files(p)?;
    if files.is_empty() {
        crate::params::need_str(p, "path")?;
    }
    for f in &files {
        if !f.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk")) {
            return Err(format!(
                "{} isn't an .apk: bundletool picks a device's splits out of an .aab or .apks, so check those APKs",
                f.display()
            ));
        }
    }
    Ok(files)
}

fn read(path: &Path) -> Result<Apk, String> {
    let named = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(named)?;
    let meta = file.metadata().map_err(named)?;
    if !meta.is_file() {
        return Err(format!("{} isn't a file", path.display()));
    }
    core::read(&path.display().to_string(), &mut file, meta.len()).map_err(|e| format!("{}: {e}", path.display()))
}

/// What the files `p` names hold.
pub(crate) fn apks(p: &Value) -> Result<Vec<Apk>, String> {
    files(p)?.iter().map(|f| read(f)).collect()
}

/// The device's side: its properties in one shell, and the installed copy's signer.
fn facts(adb: &Adb, apks: &[Apk]) -> Result<DeviceFacts, String> {
    let (_, text) = adb.shell_output(core::DEVICE_COMMAND, adb.deadlines.query)?;
    let mut facts = DeviceFacts::from_output(&text);
    let package = apks.iter().find_map(|a| Some(a.manifest.as_ref().ok()?.package.as_str()));
    // Its name goes in a shell line, so one that isn't a package name is asked nothing.
    if let Some(package) = package.and_then(|p| sim_android::apps::package_name(p).ok()) {
        facts.installed = match adb.is_installed_for(package, None) {
            Ok(false) => None,
            Ok(true) => Some(crate::install_guard::installed_signers(adb, package)),
            Err(e) => Some(Err(format!("whether `{package}` is installed can't be read: {e}"))),
        };
    }
    Ok(facts)
}

/// The method: `adb` is the named device's, `None` for the files alone.
pub(crate) fn call(p: &Value, adb: Option<&Adb>) -> Result<Value, String> {
    let apks = apks(p)?;
    let facts = adb.map(|adb| facts(adb, &apks)).transpose()?;
    Ok(answer(&apks, facts.as_ref(), &core::check(&apks, facts.as_ref())))
}

fn answer(apks: &[Apk], facts: Option<&DeviceFacts>, report: &Report) -> Value {
    let base = core::subject(apks).map(|(_, manifest)| manifest);
    json!({
        "verdict": report.verdict(),
        "findings": report.findings,
        "not_checked": report.not_checked,
        "files": apks.iter().map(|a| &a.file).collect::<Vec<_>>(),
        "package": base.map(|m| &m.package),
        "version_code": base.map(|m| m.version_code),
        "version_name": base.and_then(|m| m.version_name.as_ref()?.as_ref().ok()),
        "device": facts.map(|f| json!({
            "api": f.api,
            "abis": f.abis,
            "page_size": f.page_size,
            "installed": match &f.installed {
                None => Some(false),
                Some(Ok(_)) => Some(true),
                Some(Err(_)) => None,
            },
        })),
    })
}

/// `error`, an install's of `files` over `adb`, with what the check finds that the package manager
/// refuses. Unchanged when the package manager refused nothing (no `INSTALL_…` code: no device, a
/// timeout), when nothing matches, and when the check itself can't run.
pub(crate) fn beside(error: String, files: &[PathBuf], adb: impl FnOnce() -> Result<Adb, String>) -> String {
    if sim_core::android_install::failure_code(&error).is_none() {
        return error;
    }
    let Ok(apks) = files.iter().map(|f| read(f)).collect::<Result<Vec<_>, _>>() else { return error };
    let facts = adb().and_then(|adb| facts(&adb, &apks)).ok();
    error + &core::check(&apks, facts.as_ref()).beside_failure()
}

#[cfg(test)]
mod tests {
    use sim_core::apk_check::testing::apk;
    use sim_core::axml::testing::{Element, Value as Attr};

    use super::*;

    /// #6015: the version name beside the code, in the answer the schema describes.
    #[test]
    fn the_answer_has_the_version_name_or_says_why_not() {
        let dir = sim_core::scratch::Scratch::new("simee-6015");
        let write = |file: &str, more: &[(&str, Attr<'_>)]| {
            let attrs = [&[("package", Attr::Text("com.example.app")), ("android:versionCode", Attr::Int(7))], more].concat();
            let manifest: [Element<'_>; 1] = [("manifest", &attrs)];
            std::fs::write(dir.join(file), apk(&manifest, &[], Some(b"certificate"))).expect("writes");
            dir.join(file)
        };
        let ask = |p: Value| {
            let answer = call(&p, None).expect("answers");
            assert!(crate::outputs::conforms(&crate::output_schema("apk_check").expect("schema"), &answer), "{answer}");
            let said = answer["not_checked"].as_array().expect("a list").iter().any(|n| n["check"] == "version_name");
            (answer["version_code"].clone(), answer["version_name"].clone(), said)
        };
        let plain = write("base.apk", &[("android:versionName", Attr::Text("1.2.3"))]);
        assert_eq!(ask(json!({"path": plain})), (json!(7), json!("1.2.3"), false));
        let split = write("config.en.apk", &[("split", Attr::Text("config.en"))]);
        assert_eq!(ask(json!({"path": split, "paths": [plain]})), (json!(7), json!("1.2.3"), false), "the base's");
        let resource = write("resource.apk", &[("android:versionName", Attr::Resource(0x7f01_0001))]);
        assert_eq!(ask(json!({"path": resource})), (json!(7), Value::Null, true));
        assert_eq!(ask(json!({"path": write("none.apk", &[])})), (json!(7), Value::Null, false));
    }
}
