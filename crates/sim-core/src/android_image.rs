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

/// The tag a bare API level (`--system-image 36`) takes: the one `emu -provision` defaults to.
pub const DEFAULT_TAG: &str = "google_apis";

/// A system image by its parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageSpec {
    /// The API level without the `android-` prefix (`36`, `36.1`, `36-ext17`, `Baklava`).
    pub api: String,
    pub tag: String,
    pub abi: String,
}

impl ImageSpec {
    /// The SDK package id: `system-images;android-36;google_apis;arm64-v8a`.
    pub fn package(&self) -> String {
        format!("system-images;android-{};{};{}", self.api, self.tag, self.abi)
    }
}

/// What `--system-image` names: a full package id or sysdir path passes through (its parts are
/// read when it has all four), and a bare API level (`36` or `android-36`) takes the default tag
/// and `host_abi`; anything else is an error.
pub fn resolve_spec(spec: &str, host_abi: &str) -> Result<ImageSpec, String> {
    let spec = spec.trim();
    let parts: Vec<&str> = spec.split([';', '/']).collect();
    if let [images, api, tag, abi] = parts[..]
        && images == "system-images"
        && !api.is_empty()
        && !tag.is_empty()
        && !abi.is_empty()
    {
        return Ok(ImageSpec { api: api.strip_prefix("android-").unwrap_or(api).to_owned(), tag: tag.to_owned(), abi: abi.to_owned() });
    }
    let api = spec.strip_prefix("android-").unwrap_or(spec);
    if !api.is_empty()
        && api.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && api.starts_with(|c: char| c.is_ascii_alphanumeric())
    {
        return Ok(ImageSpec { api: api.to_owned(), tag: DEFAULT_TAG.to_owned(), abi: host_abi.to_owned() });
    }
    Err(format!("`{spec}` is neither an API level (36, android-36) nor a system image (system-images;android-36;google_apis;{host_abi})"))
}

/// Whether `spec` is a bare API level, which only [`resolve_spec`] can turn into an image.
pub fn is_bare_api(spec: &str) -> bool {
    let s = spec.trim();
    !s.contains([';', '/']) && !s.is_empty()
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

    #[test]
    fn a_bare_api_level_takes_the_default_tag_and_the_host_abi() {
        for spec in ["36", "android-36", " 36 "] {
            let s = resolve_spec(spec, "x86_64").expect("api");
            assert_eq!(s.package(), "system-images;android-36;google_apis;x86_64", "{spec}");
        }
        assert_eq!(resolve_spec("36-ext17", "arm64-v8a").expect("ext").package(), "system-images;android-36-ext17;google_apis;arm64-v8a");
    }

    #[test]
    fn a_full_package_or_sysdir_keeps_its_own_parts() {
        let id = "system-images;android-34;google_apis_playstore;x86_64";
        let want = ImageSpec { api: "34".into(), tag: "google_apis_playstore".into(), abi: "x86_64".into() };
        assert_eq!(resolve_spec(id, "arm64-v8a"), Ok(want.clone()));
        assert_eq!(resolve_spec("system-images/android-34/google_apis_playstore/x86_64", "arm64-v8a"), Ok(want));
    }

    #[test]
    fn junk_is_refused_and_only_a_bare_level_is_bare() {
        assert!(resolve_spec("", "x86_64").is_err());
        assert!(resolve_spec("a b", "x86_64").is_err());
        assert!(resolve_spec("/tmp/image", "x86_64").is_err());
        assert!(is_bare_api("36") && is_bare_api("android-36"));
        assert!(!is_bare_api("system-images;android-36;google_apis;x86_64") && !is_bare_api(""));
    }
}
