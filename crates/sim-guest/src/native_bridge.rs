//! A device's ABIs and its native bridge (#3046): what `info` reports so an arm64-only app's
//! `UnsatisfiedLinkError` on an x86_64 image says why. Pure parsing of three system properties.

use serde::Serialize;

/// The properties [`Abis::from_props`] reads, as one `adb shell` command printing one line each.
pub const PROPS_COMMAND: &str = "getprop ro.product.cpu.abilist; getprop ro.dalvik.vm.native.bridge; getprop ro.enable.native.bridge.exec";

/// The device's ABIs and whether a native bridge translates the ones its CPU lacks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Abis {
    /// `ro.product.cpu.abilist`, in preference order.
    pub supported: Vec<String>,
    /// `ro.dalvik.vm.native.bridge`: the bridge library the runtime loads, `None` when unset or `0`.
    pub bridge_library: Option<String>,
    /// The bridge is named and `ro.enable.native.bridge.exec` isn't `0`: foreign-ABI code can run.
    pub native_bridge: bool,
}

impl Abis {
    /// Reads [`PROPS_COMMAND`]'s output: one line per property, a blank line for an unset one.
    pub fn from_props(output: &str) -> Self {
        let mut lines = output.lines().map(str::trim);
        let supported = crate::wear::parse_abis(lines.next().unwrap_or(""));
        let bridge = lines.next().unwrap_or("");
        let exec = lines.next().unwrap_or("");
        let bridge_library = (!bridge.is_empty() && bridge != "0").then(|| bridge.to_owned());
        let native_bridge = bridge_library.is_some() && exec != "0";
        Self { supported, bridge_library, native_bridge }
    }

    /// A one-line reason an arm64-only app can't load its libraries here, when that follows from
    /// the properties: no native bridge on a device whose first ABI isn't an Arm one.
    pub fn arm_only_note(&self) -> Option<String> {
        let first = self.supported.first()?;
        if self.native_bridge || first.starts_with("arm") {
            return None;
        }
        let abilist = self.supported.join(",");
        Some(match &self.bridge_library {
            Some(lib) => format!(
                "this device runs {first} code (abilist: {abilist}); its native bridge {lib} is present but switched off (ro.enable.native.bridge.exec=0), so an app with only arm64-v8a libraries can't load them"
            ),
            None => format!(
                "this device runs {first} code only (abilist: {abilist}) and has no native bridge, so an app with only arm64-v8a libraries can't load them"
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_translating_x86_image() {
        let a = Abis::from_props("x86_64,x86,arm64-v8a,armeabi-v7a,armeabi\nlibndk_translation.so\n1\n");
        assert_eq!(a.supported, ["x86_64", "x86", "arm64-v8a", "armeabi-v7a", "armeabi"]);
        assert_eq!((a.bridge_library.as_deref(), a.native_bridge), (Some("libndk_translation.so"), true));
        assert_eq!(a.arm_only_note(), None);
    }

    #[test]
    fn an_x86_image_without_a_bridge_says_why() {
        let a = Abis::from_props("x86_64,x86\n\n\n");
        assert_eq!((a.bridge_library.as_deref(), a.native_bridge), (None, false));
        assert!(a.arm_only_note().expect("note").contains("no native bridge"));
        assert_eq!(Abis::from_props("x86_64\n0\n").bridge_library, None);
    }

    #[test]
    fn the_exec_switch_turns_a_named_bridge_off() {
        let a = Abis::from_props("x86_64\nlibndk_translation.so\n0\n");
        assert_eq!((a.bridge_library.as_deref(), a.native_bridge), (Some("libndk_translation.so"), false));
        assert!(a.arm_only_note().expect("note").contains("present but switched off"));
    }

    #[test]
    fn an_arm_guest_needs_no_bridge_and_empty_output_says_nothing() {
        assert_eq!(Abis::from_props("arm64-v8a\n\n").arm_only_note(), None);
        assert_eq!(Abis::from_props(""), Abis::default());
        assert_eq!(Abis::default().arm_only_note(), None);
    }
}
