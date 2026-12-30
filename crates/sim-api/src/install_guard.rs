//! `install` and `uninstall`'s guards on Android (#4780), as AutoMobile's `installApp` and
//! `uninstallApp` have them. `signing_sha256`: the installed copy must have exactly these signing
//! certificates before it is replaced or removed. `allow_destructive_recovery`: an install the
//! device refuses because the installed copy is newer or signed with another key uninstalls it, with
//! its data, and runs once more. The rules are `sim_core::android_install`'s.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_core::android_install as rules;
use sim_core::intent::User;

use crate::params::{opt_bool, str_param, strings};

/// The APKs in the directory `dir`, the base first.
pub(crate) fn splits_in(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let names = rules::split_files(entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()));
    if names.is_empty() {
        return Err(format!("{} has no .apk in it: give a base APK and its splits", dir.display()));
    }
    Ok(names.into_iter().map(|n| dir.join(n)).collect())
}

/// The files an `install` or `apk_check` names: `path` (a directory of splits is every APK in it, the
/// base first, #4780), then `paths`.
pub(crate) fn files(p: &Value) -> Result<Vec<PathBuf>, String> {
    if p.get("paths").is_some_and(|v| !v.is_null() && !v.is_array()) {
        return Err("`paths` is a list of .apk paths".into());
    }
    let mut files: Vec<PathBuf> = str_param(p, "path").map(PathBuf::from).into_iter().collect();
    if let [dir] = files.as_slice()
        && dir.is_dir()
    {
        files = splits_in(dir)?;
    }
    files.extend(strings(p, "paths").into_iter().map(PathBuf::from));
    Ok(files)
}

/// The package of the APK at `file`, or with `set` of the base APK in the APK set there.
pub(crate) fn package_of(file: Option<&PathBuf>, set: bool) -> Result<String, String> {
    let file = file.ok_or("no file to read a package name from")?;
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let name = if set {
        sim_core::install_identity::apk_set_base(&bytes).and_then(|base| sim_core::install_identity::apk_package(&base))
    } else {
        sim_core::install_identity::apk_package(&bytes)
    };
    let name = name.ok_or_else(|| format!("{}: no package name in its base APK's AndroidManifest.xml", file.display()))?;
    sim_android::apps::package_name(&name)?;
    Ok(name)
}

/// The certificates the installed `package` is signed with, as `app_info` lists them.
pub(crate) fn installed_signers(adb: &Adb, package: &str) -> Result<Vec<String>, String> {
    let sources = adb.app_sources(package)?;
    if let Some(why) = sources.signing_error {
        return Err(format!("the installed `{package}`'s signing certificates can't be read ({why}), so it is left as it is"));
    }
    let mut signing = sources.signing_block.as_deref().map(sim_core::apk_sign::signers).unwrap_or_default();
    if signing.certificates.is_empty() {
        signing = sim_core::apk_sign::v1_signers(&sources.v1_signatures);
    }
    Ok(signing.certificates)
}

/// `uninstall`'s check: the app must be there, signed by exactly `expected`.
pub(crate) fn before_uninstall(adb: &Adb, package: &str, user: Option<&User>, expected: &[String]) -> Result<(), String> {
    if !adb.is_installed_for(package, user)? {
        return Err(format!("`{package}` isn't installed, so there is no signer to check"));
    }
    rules::check_signers(package, expected, &installed_signers(adb, package)?)
}

/// What an `install` checks and may undo.
pub(crate) struct Guard {
    signers: Option<Vec<String>>,
    recover: bool,
}

impl Guard {
    pub(crate) fn read(p: &Value, existing: bool, user: bool) -> Result<Guard, String> {
        let guard = Guard { signers: rules::signers(p)?, recover: opt_bool(p, "allow_destructive_recovery")?.unwrap_or(false) };
        if existing && guard.any() {
            return Err("`signing_sha256` and `allow_destructive_recovery` take an app's files (`path`), not `existing`".into());
        }
        if user && guard.recover {
            return Err("`allow_destructive_recovery` uninstalls the app for every user: leave out `user`".into());
        }
        Ok(guard)
    }

    pub(crate) fn any(&self) -> bool {
        self.signers.is_some() || self.recover
    }

    /// Runs `install` for `package`: after the signer check, and when the device refuses it for a
    /// reason an uninstall gets past, once more after one. The answer then says what was `recovered`.
    pub(crate) fn install(&self, adb: &Adb, package: &str, mut install: impl FnMut() -> Result<Value, String>) -> Result<Value, String> {
        if let Some(expected) = &self.signers
            && adb.is_installed_for(package, None)?
        {
            rules::check_signers(package, expected, &installed_signers(adb, package)?)?;
        }
        let refused = match install() {
            Err(e) if self.recover => e,
            done => return done,
        };
        let Some(code) = rules::uninstall_gets_past(&refused) else { return Err(refused) };
        adb.uninstall(package).map_err(|e| format!("{refused}; and uninstalling `{package}` to get past it failed: {e}"))?;
        let mut answer = install()
            .map_err(|e| format!("`{package}` was uninstalled, with its data, to get past {code}, and the install failed again: {e}"))?;
        answer["recovered"] = json!({"from": code, "bundle_id": package, "data_kept": false});
        Ok(answer)
    }
}
