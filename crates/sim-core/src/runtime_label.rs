//! How a runtime id reads in a list: `iOS 26.5`, `iOS 27.2 (iPhone19.4)`, `Android 36 · google_apis`.

/// `com.apple.CoreSimulator.SimRuntime.iOS-26-5` → `iOS 26.5`;
/// a device-specific runtime keeps its variant apart from the version:
/// `...iOS-27-2-iPhone19-4` → `iOS 27.2 (iPhone19.4)`;
/// `system-images;android-36;google_apis;arm64-v8a` → `Android 36 · google_apis`.
/// An id that isn't one of these shapes comes back as its last dotted part.
pub fn runtime_label(id: &str) -> String {
    if let Some(["system-images", platform, tag, _abi]) = id.contains(';').then(|| id.split(';').collect::<Vec<_>>()).as_deref() {
        return format!("Android {} · {tag}", platform.trim_start_matches("android-"));
    }
    let tail = id.rsplit('.').next().unwrap_or(id);
    let Some((platform, rest)) = tail.split_once('-') else {
        return tail.to_owned();
    };
    // The version is the leading all-digit parts; whatever follows names a build or device.
    let parts: Vec<&str> = rest.split('-').collect();
    let n = parts.iter().take_while(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).count();
    if n == 0 {
        return format!("{platform} {}", rest.replace('-', "."));
    }
    let version = parts[..n].join(".");
    if n == parts.len() { format!("{platform} {version}") } else { format!("{platform} {version} ({})", parts[n..].join(".")) }
}

#[cfg(test)]
mod tests {
    use super::runtime_label;

    #[test]
    fn plain_versions() {
        assert_eq!(runtime_label("com.apple.CoreSimulator.SimRuntime.iOS-26-5"), "iOS 26.5");
        assert_eq!(runtime_label("com.apple.CoreSimulator.SimRuntime.tvOS-18-0"), "tvOS 18.0");
    }

    #[test]
    fn device_specific_runtime_keeps_its_variant_out_of_the_version() {
        assert_eq!(runtime_label("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"), "iOS 27.2 (iPhone19.4)");
    }

    #[test]
    fn android_and_odd_ids() {
        assert_eq!(runtime_label("system-images;android-36;google_apis;arm64-v8a"), "Android 36 · google_apis");
        assert_eq!(runtime_label("weird"), "weird");
        assert_eq!(runtime_label("x.iOS-beta"), "iOS beta");
    }
}
