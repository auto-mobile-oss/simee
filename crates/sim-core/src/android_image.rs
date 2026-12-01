//! Refusing to create an AVD for a system image that isn't installed (#1437): the pure
//! decision and its wording. The caller lists the installed images (`sim-android`'s runtimes)
//! and writes nothing when this says no.

/// `Ok` when `sysdir` (`system-images/android-36/google_apis/arm64-v8a`) is among `installed`
/// (package ids such as `system-images;android-36;google_apis;arm64-v8a`), else the refusal:
/// the image isn't installed, which installed images share its API level and variant (else the
/// API level), and how to install it.
pub fn check_installed(sysdir: &str, installed: &[String]) -> Result<(), String> {
    let id = sysdir.replace('/', ";");
    if installed.contains(&id) {
        return Ok(());
    }
    let parts: Vec<&str> = id.split(';').collect();
    let (api, tag, abi) =
        (parts.get(1).copied().unwrap_or_default(), parts.get(2).copied().unwrap_or_default(), parts.get(3).copied().unwrap_or_default());
    let level = api.strip_prefix("android-").unwrap_or(api);
    let part = |i: &str, n: usize| i.split(';').nth(n).unwrap_or_default().to_owned();
    let same: Vec<&String> = installed.iter().filter(|i| part(i, 1) == api && part(i, 2) == tag).collect();
    let same_api: Vec<&String> = installed.iter().filter(|i| part(i, 1) == api).collect();
    let (scope, list) = if !same.is_empty() { (format!("for API {level} {tag}"), same) } else { (format!("for API {level}"), same_api) };
    let shown = if list.is_empty() {
        format!("No installed image is {scope}")
    } else {
        format!("Installed images {scope}: {}", list.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "))
    };
    let all = if installed.is_empty() { " No system images are installed.".to_owned() } else { String::new() };
    // The ABI too: provision defaults it (arm64-v8a, or x86_64 in software mode), so a hint
    // without it can install a different image than the one asked for.
    let hint =
        if abi.is_empty() { format!("emu -provision {level} -tag {tag}") } else { format!("emu -provision {level} -tag {tag} -abi {abi}") };
    Err(format!(
        "system image `{id}` isn't installed. {shown}.{all} Install one with `{hint}` \
         (`emu -list-images` lists what can be installed); nothing was created."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn an_installed_image_passes() {
        let have = ids(&["system-images;android-36;google_apis;arm64-v8a"]);
        assert_eq!(check_installed("system-images/android-36/google_apis/arm64-v8a", &have), Ok(()));
    }

    #[test]
    fn a_missing_image_lists_the_same_api_and_variant() {
        let have = ids(&[
            "system-images;android-36;google_apis;arm64-v8a",
            "system-images;android-36;google_apis;x86_64",
            "system-images;android-36;google_apis_playstore;arm64-v8a",
            "system-images;android-34;google_apis;arm64-v8a",
        ]);
        let err = check_installed("system-images/android-36/google_apis/riscv", &have).expect_err("missing");
        assert!(err.starts_with("system image `system-images;android-36;google_apis;riscv` isn't installed."), "{err}");
        assert!(err.contains(
            "for API 36 google_apis: system-images;android-36;google_apis;arm64-v8a, system-images;android-36;google_apis;x86_64."
        ));
        assert!(!err.contains("android-34") && !err.contains("playstore"), "{err}");
        assert!(err.contains("`emu -provision 36 -tag google_apis -abi riscv`") && err.contains("`emu -list-images`"), "{err}");
    }

    #[test]
    fn a_missing_variant_falls_back_to_the_api_then_to_nothing() {
        let have = ids(&["system-images;android-36;google_apis;arm64-v8a"]);
        let err = check_installed("system-images/android-36/android-wear/arm64-v8a", &have).expect_err("missing");
        assert!(err.contains("Installed images for API 36: system-images;android-36;google_apis;arm64-v8a."), "{err}");
        let err = check_installed("system-images/android-99/google_apis/arm64-v8a", &have).expect_err("missing");
        assert!(err.contains("No installed image is for API 99."), "{err}");
        let err = check_installed("system-images/android-99/google_apis/arm64-v8a", &[]).expect_err("none");
        assert!(err.contains("No system images are installed."), "{err}");
    }
}
