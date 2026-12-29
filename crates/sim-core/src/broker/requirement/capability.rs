//! `capabilities` (#5634): what a device has to be able to do beyond its hardware and OS, read from
//! its system image or runtime and the host alone, before anything boots.

use serde::{Deserialize, Serialize};

use crate::platform::Platform;

/// One capability a requirement may ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Google's or Apple's push service can deliver to the device (docs/push.md). Android: a
    /// `google_apis*` image, which has Play services. iOS: an iOS 16 or later runtime on an Apple
    /// silicon host. Whether an app gets its pushes is `push_readiness`'s to say.
    RealPush,
}

impl Capability {
    /// Whether a device made from `runtime` (a system image package or simulator runtime
    /// identifier) on a host that runs `host_abi` has it. What can't be told from those is no.
    pub fn met(self, platform: Platform, runtime: &str, host_abi: &str) -> bool {
        match (self, platform) {
            (Self::RealPush, Platform::Android) => has_play_services(runtime),
            (Self::RealPush, Platform::Ios) => host_abi == "arm64-v8a" && ios_major(runtime).is_some_and(|major| major >= REAL_PUSH_IOS),
        }
    }

    /// What has it, for a refusal.
    pub fn needs(self, platform: Platform) -> &'static str {
        match (self, platform) {
            (Self::RealPush, Platform::Android) => "real_push (a google_apis or google_apis_playstore image)",
            (Self::RealPush, Platform::Ios) => "real_push (iOS 16 or later on an Apple silicon Mac)",
        }
    }
}

/// The first iOS whose simulators get remote notifications (Xcode 14's release notes).
pub const REAL_PUSH_IOS: u64 = 16;

/// Whether a system image's tag says it carries Google's APIs: `google_apis`,
/// `google_apis_playstore` and their `_ps16k` forms.
fn has_play_services(package: &str) -> bool {
    package.split(';').nth(2).is_some_and(|tag| tag.starts_with("google_apis"))
}

/// The major release in `com.apple.CoreSimulator.SimRuntime.iOS-27-2`; `None` for another OS.
fn ios_major(runtime: &str) -> Option<u64> {
    runtime.rsplit('.').next()?.strip_prefix("iOS-")?.split('-').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_push_is_play_services_or_a_new_enough_ios_on_apple_silicon() {
        let android = |tag: &str| Capability::RealPush.met(Platform::Android, &format!("system-images;android-36;{tag};x86_64"), "x86_64");
        for tag in ["google_apis", "google_apis_playstore", "google_apis_playstore_ps16k"] {
            assert!(android(tag), "{tag}");
        }
        for tag in ["default", "aosp_atd", "android-automotive", ""] {
            assert!(!android(tag), "{tag}");
        }
        assert!(!Capability::RealPush.met(Platform::Android, "android-36", "arm64-v8a"), "no tag, no proof");
        let ios = |os: &str, abi: &str| Capability::RealPush.met(Platform::Ios, &format!("com.apple.CoreSimulator.SimRuntime.{os}"), abi);
        assert!(ios("iOS-16-4", "arm64-v8a") && ios("iOS-27-2-iPhone19-4", "arm64-v8a"));
        assert!(!ios("iOS-15-5", "arm64-v8a") && !ios("iOS-27-2", "x86_64") && !ios("tvOS-26-5", "arm64-v8a"));
    }
}
