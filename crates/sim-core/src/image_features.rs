//! Renderer features a system image asks for in its `advancedFeatures.ini`: the guest-side names
//! the image lists and the gfxstream features stock turns on for them. Pure data, so the mapping
//! builds and tests on every host (Windows included); only the renderer that takes the result is
//! macOS and Linux.

/// Guest-side features an image's `advancedFeatures.ini` turns on (left) and the renderer
/// feature stock turns on for them (right): stock 37.2.13 sets gfxstream's `YuvCache` only
/// when the image lists `YUVCache`, and `Yuv420888ToNv21` only for `YUV420888toNV21` (its
/// `-verbose` log: "gfxstreamFeature:YuvCache = 1" on `ai-glasses` 36, which lists the first
/// and not the second, "Yuv420888ToNv21 = 0"). The image's gralloc asks the host for what it
/// was built with: the ranchu mapper reads a YUV buffer back only through the YUV cache, and
/// aborts when the host doesn't offer it ("Assertion failed: !rcEnc->hasYUVCache()", the
/// glasses' video decoder, #1519).
pub const FROM_IMAGE: [(&str, &str); 2] = [("YUVCache", "YuvCache"), ("YUV420888toNV21", "Yuv420888ToNv21")];

/// The renderer features of [`FROM_IMAGE`] whose image feature `image_has` says is on, in
/// [`FROM_IMAGE`]'s order.
pub fn renderer_features(image_has: impl Fn(&str) -> bool) -> Vec<&'static str> {
    FROM_IMAGE.iter().filter(|(image, _)| image_has(image)).map(|&(_, renderer)| renderer).collect()
}

/// Renderer features that change what the guest's own library must send, with the image feature
/// that says it does. gfxstream turns them on by itself and stock turns them off for an image that
/// doesn't list them. With `VulkanQueueSubmitWithCommands` the host expects a sequence number
/// before each Vulkan call; API 30's encoder doesn't know it and sends none, so its first Vulkan
/// call was never answered and Chrome's GPU process hung on it, a black page (#3275).
pub const ONLY_IF_LISTED: [&str; 1] = ["VulkanQueueSubmitWithCommands"];

/// The renderer features of [`ONLY_IF_LISTED`] to turn off: those `image_lacks` says the image's
/// list leaves out. An image with no list at all lacks nothing: it keeps the renderer's defaults.
pub fn renderer_features_off(image_lacks: impl Fn(&str) -> bool) -> Vec<&'static str> {
    ONLY_IF_LISTED.into_iter().filter(|name| image_lacks(name)).collect()
}

/// The image tag whose images keep the YUV cache off: on google-xr 34 with it on, playing a
/// video makes SurfaceFlinger's RenderEngine abort ("Failed to create a valid texture ...
/// format:842094169", YV12) and SystemUI restarts, while with it off the software decoder
/// crashes instead (`media.swcodec`), which is less disruptive. Until emu's RenderEngine can
/// import YV12 buffers this is the one departure from stock (docs/android.md, #1519).
pub const NO_YUV_CACHE_TAG: &str = "google-xr";

/// [`renderer_features`] for an image with the comma-separated `tags` (`tag.id`): without
/// `YuvCache` when the image carries [`NO_YUV_CACHE_TAG`]. `EMU_RENDERER_FEATURES` is applied
/// after this list, so `YuvCache:enabled` still forces it on.
pub fn renderer_features_for(tags: &str, image_has: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let no_cache = tags.split(',').any(|t| t.trim() == NO_YUV_CACHE_TAG);
    let mut features = renderer_features(image_has);
    if no_cache {
        features.retain(|&f| f != "YuvCache");
    }
    features
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_image_feature_turns_on_its_renderer_feature_only() {
        let of = |listed: &[&str]| renderer_features(|name| listed.contains(&name));
        // ai-glasses 36 and the canary phones list YUVCache but not YUV420888toNV21 (#1519).
        assert_eq!(of(&["HostComposition", "YUVCache", "VulkanVirtualQueue"]), ["YuvCache"]);
        assert_eq!(of(&["YUV420888toNV21", "YUVCache"]), ["YuvCache", "Yuv420888ToNv21"]);
        assert_eq!(of(&["YUV420888toNV21"]), ["Yuv420888ToNv21"]);
        assert!(of(&["GLDirectMem"]).is_empty());
        // Names are matched exactly, as the ini spells them.
        assert!(of(&["yuvcache", "YuvCache"]).is_empty());
    }

    #[test]
    fn a_guest_that_sends_no_sequence_numbers_is_not_asked_for_them() {
        assert_eq!(renderer_features_off(|_| true), ["VulkanQueueSubmitWithCommands"]);
        assert!(renderer_features_off(|name| name != "VulkanQueueSubmitWithCommands").is_empty());
    }

    #[test]
    fn google_xr_keeps_the_yuv_cache_off() {
        let listed = |name: &str| matches!(name, "YUVCache" | "YUV420888toNV21");
        assert_eq!(renderer_features_for("ai-glasses", listed), ["YuvCache", "Yuv420888ToNv21"]);
        assert_eq!(renderer_features_for("google_apis_playstore", listed), ["YuvCache", "Yuv420888ToNv21"]);
        assert_eq!(renderer_features_for("", listed), ["YuvCache", "Yuv420888ToNv21"]);
        assert_eq!(renderer_features_for("google-xr", listed), ["Yuv420888ToNv21"]);
        assert_eq!(renderer_features_for("a, google-xr", |n| n == "YUVCache"), Vec::<&str>::new());
    }

    #[test]
    fn the_override_is_applied_after_the_list_so_it_wins() {
        // machine.rs appends EMU_RENDERER_FEATURES after these, so "YuvCache:enabled" turns the
        // cache on for google-xr even though the list omits it.
        assert!(!renderer_features_for("google-xr", |n| n == "YUVCache").contains(&"YuvCache"));
    }
}
