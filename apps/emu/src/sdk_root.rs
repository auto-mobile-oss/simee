// The SDK root `build.rs` bakes into emu's rpaths. `build.rs` includes this file with `#[path]`
// (a build script can't depend on the crate's own code); `main.rs` includes it for its tests only.
#![allow(dead_code)]

/// The SDK root for the build machine, in the order the runtime uses (`emu_avd::Env::resolve`,
/// `SdkChoice`): `ANDROID_HOME` when it is a directory, else `ANDROID_SDK_ROOT` when that is (neither: `ANDROID_HOME`), else `home`'s
/// default location. Stock tools prefer `ANDROID_HOME`; with both set to different SDKs the
/// rpaths must name the one the runtime picks.
pub fn choose(android_home: Option<&str>, android_sdk_root: Option<&str>, home: &str, is_dir: &dyn Fn(&str) -> bool) -> String {
    let set = |v: Option<&str>| v.filter(|s| !s.is_empty()).map(str::to_owned);
    match (set(android_home), set(android_sdk_root)) {
        (Some(h), Some(r)) => {
            if !is_dir(&h) && is_dir(&r) {
                r
            } else {
                h
            }
        }
        (Some(h), None) => h,
        (None, Some(r)) => r,
        (None, None) => format!("{home}/Library/Android/sdk"),
    }
}

#[cfg(test)]
mod tests {
    use super::choose;

    #[test]
    fn android_home_wins_when_both_are_set() {
        assert_eq!(choose(Some("/new"), Some("/old"), "/h", &|_| true), "/new");
    }

    #[test]
    fn android_sdk_root_is_used_when_android_home_is_not_a_directory() {
        assert_eq!(choose(Some("/gone"), Some("/old"), "/h", &|p| p == "/old"), "/old");
    }

    #[test]
    fn android_home_wins_when_neither_is_a_directory() {
        assert_eq!(choose(Some("/new"), Some("/old"), "/h", &|_| false), "/new");
    }

    #[test]
    fn a_lone_variable_is_used_as_is() {
        assert_eq!(choose(Some("/gone"), None, "/h", &|_| false), "/gone");
        assert_eq!(choose(None, Some("/old"), "/h", &|_| false), "/old");
        assert_eq!(choose(Some(""), None, "/h", &|_| false), "/h/Library/Android/sdk");
    }

    #[test]
    fn the_default_location_is_last() {
        assert_eq!(choose(None, None, "/Users/u", &|_| false), "/Users/u/Library/Android/sdk");
    }
}
