//! CarPlay on an iPhone simulator: the car display's configuration and which runtimes show it.
//!
//! CarPlay isn't a device type. The iPhone simulator's external (TVOut) screen becomes the car
//! display when the device's `extended_display.plist` asks for it ("StarkConfig") and the screen's
//! mode is set with CarPlay properties; touches then go to a CarPlay HID service.

/// The car display Simulator.app attaches by default: 800×480 at scale 2, touch only.
pub const WIDTH: u32 = 800;
pub const HEIGHT: u32 = 480;
pub const SCALE: f64 = 2.0;

/// The StarkConfig file, relative to the device's data directory. It can outlive a reboot (seen on
/// iOS 26.5, #831), so detaching writes `{stark: 0}`; the guest re-reads it whenever the TVOut
/// screen's mode changes.
pub const CONFIG_PATH: &str = "Library/Application Support/Simulator/extended_display.plist";

/// The StarkConfig plist (XML) that turns the car display on at `size` (width, height), or off.
pub fn config_plist(size: Option<(u32, u32)>) -> String {
    let body = if let Some((width, height)) = size {
        format!(
            "\t<key>hasBackButton</key>\n\t<false/>\n\t<key>hasHomeButton</key>\n\t<false/>\n\t<key>hasTouchScreen</key>\n\t<true/>\n\
             \t<key>hasTouchScreenLofi</key>\n\t<false/>\n\t<key>hasWheel</key>\n\t<false/>\n\t<key>hasWheelBump</key>\n\t<false/>\n\
             \t<key>height</key>\n\t<integer>{height}</integer>\n\t<key>protocols</key>\n\t<array/>\n\t<key>scale</key>\n\t<real>{SCALE:.1}</real>\n\
             \t<key>stark</key>\n\t<true/>\n\t<key>width</key>\n\t<integer>{width}</integer>\n"
        )
    } else {
        "\t<key>stark</key>\n\t<integer>0</integer>\n".to_owned()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n{body}</dict>\n</plist>\n"
    )
}

/// The car display an iOS 27 runtime gets: TVOut's one fixed mode. iOS 27's TVOut refuses 800×480
/// (`Unsupported Mode: 800x480@60hz`, #831).
pub const IOS27_WIDTH: u32 = 720;

/// The launchd job of the app that draws the car display (CarPlay.app).
pub const CARPLAY_APP_JOB: &str = "com.apple.CarPlayApp";

/// The file name of the CarPlayApp shim's dylib as simee inserts it.
pub const SHIM_NAME: &str = "libsimee-carplay.dylib";

/// How simee attaches CarPlay on one runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The TVOut mode's size in pixels, which is also the StarkConfig's.
    pub width: u32,
    pub height: u32,
    /// Whether CarPlayApp needs the shim that adds `-[CARSession appearancePreference]`: iOS 27's
    /// CarPlayApp calls it, its CarKit lacks it, and it crashes on every connect (an Apple bug,
    /// #831). The shim adds the method only where the class lacks it.
    pub shim: bool,
}

/// How an iPhone on this runtime (`com.apple.CoreSimulator.SimRuntime.iOS-26-5`) shows CarPlay:
/// iOS 26 and earlier at 800×480 as Simulator.app did; iOS 27 and later at TVOut's 720×480 with
/// the CarPlayApp shim.
pub fn plan(runtime_id: &str) -> Result<Plan, String> {
    let name = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    let version = name.strip_prefix("iOS-").ok_or_else(|| format!("CarPlay needs an iOS runtime; `{runtime_id}` isn't one"))?;
    let major: u32 =
        version.split('-').next().and_then(|m| m.parse().ok()).ok_or_else(|| format!("can't read the iOS version of `{runtime_id}`"))?;
    Ok(if major >= 27 {
        Plan { width: IOS27_WIDTH, height: HEIGHT, shim: true }
    } else {
        Plan { width: WIDTH, height: HEIGHT, shim: false }
    })
}

/// Whether an iPhone on this runtime can show CarPlay: any iOS runtime ([`plan`]).
pub fn runtime_supports(runtime_id: &str) -> Result<(), String> {
    plan(runtime_id).map(|_| ())
}

/// A `DYLD_INSERT_LIBRARIES` value (`:`-separated) with every library named `name` taken out and
/// `path` appended when given, keeping the other libraries in their order.
pub fn dyld_insert_with(current: &str, name: &str, path: Option<&str>) -> String {
    let named = |p: &str| p.rsplit('/').next() == Some(name);
    current.split(':').filter(|p| !p.is_empty() && !named(p)).chain(path).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_turns_the_car_display_on_and_off() {
        let on = config_plist(Some((WIDTH, HEIGHT)));
        assert!(on.starts_with("<?xml"));
        assert!(on.contains("<key>stark</key>\n\t<true/>"));
        assert!(on.contains("<key>width</key>\n\t<integer>800</integer>"));
        assert!(on.contains("<key>height</key>\n\t<integer>480</integer>"));
        assert!(on.contains("<key>scale</key>\n\t<real>2.0</real>"));
        assert!(on.contains("<key>hasTouchScreen</key>\n\t<true/>"));
        assert!(on.contains("<key>protocols</key>\n\t<array/>"));
        let off = config_plist(None);
        assert!(config_plist(Some((720, 480))).contains("<key>width</key>\n\t<integer>720</integer>"));
        assert!(off.contains("<key>stark</key>\n\t<integer>0</integer>") && !off.contains("width"));
        // Keys of a plist dict are written sorted, as PropertyListSerialization does.
        let keys: Vec<&str> = on.lines().filter_map(|l| l.trim().strip_prefix("<key>")?.strip_suffix("</key>")).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn ios_27_gets_tvouts_mode_and_the_shim() {
        let rt = "com.apple.CoreSimulator.SimRuntime.";
        let plain = Plan { width: 800, height: 480, shim: false };
        assert_eq!(plan(&format!("{rt}iOS-26-5")), Ok(plain));
        assert_eq!(plan(&format!("{rt}iOS-18-6")), Ok(plain));
        let shimmed = Plan { width: 720, height: 480, shim: true };
        assert_eq!(plan(&format!("{rt}iOS-27-0")), Ok(shimmed));
        assert_eq!(plan(&format!("{rt}iOS-27-2-iPhone19-4")), Ok(shimmed));
        assert_eq!(runtime_supports(&format!("{rt}iOS-27-2")), Ok(()));
        assert!(plan(&format!("{rt}watchOS-26-0")).expect_err("watch").contains("needs an iOS runtime"));
        assert!(plan(&format!("{rt}iOS-x")).is_err());
    }

    #[test]
    fn the_shim_joins_and_leaves_dyld_insert_libraries_alone() {
        let shim = "/d/simee/carplay-1/libsimee-carplay.dylib";
        assert_eq!(dyld_insert_with("", SHIM_NAME, Some(shim)), shim);
        assert_eq!(dyld_insert_with("/a/libcam.dylib", SHIM_NAME, Some(shim)), format!("/a/libcam.dylib:{shim}"));
        // An older shim is replaced, not kept beside the new one.
        let old = "/d/simee/carplay-0/libsimee-carplay.dylib";
        assert_eq!(dyld_insert_with(&format!("{old}:/a/libcam.dylib"), SHIM_NAME, Some(shim)), format!("/a/libcam.dylib:{shim}"));
        assert_eq!(dyld_insert_with(&format!("/a/libcam.dylib:{shim}"), SHIM_NAME, None), "/a/libcam.dylib");
        assert_eq!(dyld_insert_with(shim, SHIM_NAME, None), "");
        assert_eq!(dyld_insert_with("/a/x-libsimee-carplay.dylib", SHIM_NAME, None), "/a/x-libsimee-carplay.dylib");
    }
}
