//! adb on Google's API 36 Wear images (36 and 36.1, #5275), which now and then stop adbd for good as they finish booting.
//!
//! They are user builds whose framework takes adb for off, and only a script of the image (`ranchu-adb-setup`) starts adbd: early in
//! the boot, and again right after `sys.boot_completed`. In between, `UsbDeviceManager` applies its USB functions, `mtp`:
//!
//! 1. it sets `sys.usb.config=none`, on which init (`init.usb.rc`) stops adbd and copies `sys.usb.config` to `sys.usb.state`;
//! 2. it waits until `sys.usb.state` is `none`, which it has been since the boot began, so the wait ends at once;
//! 3. it sets `sys.usb.config=mtp` and waits 1 s for `sys.usb.state=mtp`.
//!
//! No line of the image's init files acts on `mtp` there. The wait succeeds only because init usually gets to its copy after step 3. When
//! init is quicker, the wait runs out, and `UsbDeviceManager` starts over from step 1. That second `none` stops the adbd which the script
//! has started meanwhile, and nothing starts it again: adb says `offline` until the next boot.
//!
//! [`LINES`] start the guest where such a boot ends. `UsbDeviceManager` skips all of it when `sys.usb.config` (which init sets from
//! `persist.sys.usb.config`) already is what it wants and `sys.usb.state` is the same, so nothing stops adbd at all.
//! `persist.sys.usb.config=adb` would do as well, but turns adb on in the framework, which then drops the host's key after 7 days.
//!
//! Wear images before API 36 are userdebug builds, whose framework has adb on, and those from API 37 on turn it on themselves.

use std::path::Path;

use crate::{Avd, ramdisk_props};

/// What the ramdisk's properties get. Neither property is in any of the images' own `build.prop` files, which would win.
pub const LINES: &str = "persist.sys.usb.config=mtp\nsys.usb.state=mtp\n";

/// The archive that sets [`LINES`], to append after the image's ramdisk (the file `ramdisk`), or why it can't be made. None when the
/// AVD's image doesn't need it.
pub fn for_boot(avd: &Avd, ramdisk: &Path) -> Option<Result<Vec<u8>, String>> {
    let props = avd.build_props();
    let is = |name: &str, value: &str| props.get(name).is_some_and(|v| v == value);
    if !avd.image_tags().contains("android-wear") || !is("ro.build.type", "user") || !is("ro.build.version.sdk", "36") {
        return None;
    }
    let image = std::fs::read(ramdisk).map_err(|e| format!("{}: {e}", ramdisk.display()));
    Some(image.and_then(|image| ramdisk_props::archive(&image, LINES)))
}
