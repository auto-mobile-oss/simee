//! `prototype_stamp` over the small template of `sim_core::apk_stamp::testing` and the committed test key.
#![allow(clippy::unwrap_used)]

use super::*;
use sim_core::apk_stamp;
use sim_core::apk_zip::Archive;
use sim_core::axml_edit;
use sim_core::scratch::Scratch;

fn key() -> Result<AppKey, String> {
    AppKey::from_pem(include_str!("../../sim-android/testdata/adb-testkey.pem"))
}

struct Host {
    dir: Scratch,
}

impl Host {
    fn new() -> Host {
        let dir = Scratch::new("simee-stamp");
        std::fs::write(dir.path().join("template.apk"), apk_stamp::testing::TEMPLATE).unwrap();
        std::fs::write(dir.path().join("map.apk"), apk_stamp::testing::map_template()).unwrap();
        Host { dir }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn params(&self, spec: &Value, more: Value) -> Value {
        let mut p = json!({"spec": spec, "path": self.at("out.apk"), "template": self.at("template.apk")});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    }

    fn stamp(&self, spec: &Value, more: Value) -> Result<Value, String> {
        stamp(&self.params(spec, more), &key)
    }

    /// A file of the last app stamped.
    fn file(&self, name: &str) -> Vec<u8> {
        let apk = std::fs::read(self.at("out.apk")).unwrap();
        Archive::read(&apk).unwrap().get(name, 1 << 22).unwrap()
    }
}

fn spec(id: &str) -> Value {
    json!({"id": id, "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": "Hello"}})
}

fn map_spec() -> Value {
    let mut map = spec("a");
    map["root"] = json!({"type": "map", "camera": {"lat": 1, "lng": 2, "zoom": 3}});
    map["requires"] = json!({"platform": ["map"]});
    map
}

#[test]
fn a_spec_with_a_map_is_an_app_of_the_map_template() {
    let host = Host::new();
    let out = host.stamp(&map_spec(), json!({"template": host.at("map.apk")})).unwrap();
    assert_eq!((&out["template"]["name"], &out["permissions"]), (&json!("map"), &json!(["android.permission.INTERNET"])));
    let manifest = axml_edit::describe(&axml_edit::read(&host.file("AndroidManifest.xml")).unwrap());
    assert!(manifest.contains(out["package"].as_str().unwrap()) && !manifest.contains("app.template"), "{manifest}");
    // Asked for by path, it takes a spec that has no map too.
    let plain = host.stamp(&spec("b"), json!({"template": host.at("map.apk"), "overwrite": true})).unwrap();
    assert_eq!(plain["template"]["name"], "map");
}

#[test]
fn a_clip_is_in_the_app_unpacked() {
    let host = Host::new();
    // Zeros after the header: a packed copy would be far smaller.
    let clip = [b"\0\0\0\x18ftypisom".as_slice(), &[0; 4096]].concat();
    std::fs::write(host.at("clip.mp4"), &clip).unwrap();
    let out = host.stamp(&spec("a"), json!({"assets": [{"id": "clip", "path": host.at("clip.mp4")}]})).unwrap();
    assert_eq!((&out["assets"], host.file("assets/prototype/assets/clip")), (&json!(["clip"]), clip.clone()));
    let apk = std::fs::read(out["path"].as_str().unwrap()).unwrap();
    assert!(apk.windows(clip.len()).any(|w| w == clip), "stored as it is");
}

#[test]
fn a_clip_is_in_the_app_unpacked() {
    let host = Host::new();
    // Zeros after the header: a packed copy would be far smaller.
    let clip = [b"\0\0\0\x18ftypisom".as_slice(), &[0; 4096]].concat();
    std::fs::write(host.at("clip.mp4"), &clip).unwrap();
    let out = host.stamp(&spec("a"), json!({"assets": [{"id": "clip", "path": host.at("clip.mp4")}]})).unwrap();
    assert_eq!((&out["assets"], host.file("assets/prototype/assets/clip")), (&json!(["clip"]), clip.clone()));
    let apk = std::fs::read(out["path"].as_str().unwrap()).unwrap();
    assert!(apk.windows(clip.len()).any(|w| w == clip), "stored as it is");
}

#[test]
fn a_spec_becomes_a_signed_app_of_its_own() {
    let host = Host::new();
    let mut spec = spec("news-reader");
    spec["root"] = json!({"type": "column", "children": [{"type": "image", "asset": "logo"}, {"type": "image", "asset": "hero"}]});
    spec["theme"] = json!({"colors": {"primary": "#102030", "background": "#FFF8E1"}});
    spec["requires"] = json!({"permissions": [{"name": "camera", "purpose": "To scan a page."}]});
    let png = app_icon::monogram('X', 0).unwrap().unwrap().foreground;
    std::fs::write(host.at("logo.png"), &png).unwrap();
    let out = host.stamp(&spec, json!({"assets": [{"id": "logo", "path": host.at("logo.png")}]})).unwrap();
    assert_eq!((&out["label"], &out["link_scheme"], &out["icon"]), (&json!("News Reader"), &json!("amp-news-reader"), &json!("monogram")));
    assert_eq!((&out["icon_background"], &out["splash_background"]), (&json!("#102030"), &json!("#FFF8E1")));
    assert_eq!(out["permissions"], json!(["android.permission.CAMERA", "android.permission.INTERNET"]));
    assert_eq!((&out["assets"], &out["assets_missing"]), (&json!(["logo"]), &json!(["hero"])));
    let baked: Value = serde_json::from_slice(&host.file("assets/prototype/spec.json")).unwrap();
    assert_eq!((baked, host.file("assets/prototype/assets/logo")), (spec.clone(), png));
    let manifest = axml_edit::describe(&axml_edit::read(&host.file("AndroidManifest.xml")).unwrap());
    assert!(manifest.contains(out["package"].as_str().unwrap()) && manifest.contains("News Reader"), "{manifest}");
    assert_eq!(out["template"]["name"], "base");
    // `apk_check` finds nothing wrong with what was written, and the same call writes the same bytes.
    let check = crate::apk_check::call(&json!({"path": host.at("out.apk")}), None).unwrap();
    assert_eq!((&check["verdict"], &check["package"]), (&json!("nothing_found"), &out["package"]), "{check}");
    let again = host.stamp(&spec, json!({"assets": [{"id": "logo", "path": host.at("logo.png")}]})).unwrap();
    assert_eq!(again["sha256"], out["sha256"]);
    // Another spec is another app, and doesn't replace the first one's file unasked.
    assert!(host.stamp(&self::spec("todo"), json!({})).unwrap_err().contains("overwrite: true"));
    let other = host.stamp(&self::spec("todo"), json!({"overwrite": true})).unwrap();
    assert_ne!((&other["package"], &other["link_scheme"]), (&out["package"], &out["link_scheme"]));
}

#[test]
fn the_icon_is_a_png_or_jpeg_asset_a_letter_or_the_templates() {
    let host = Host::new();
    let foreground = "res/drawable-nodpi-v4/prototype_icon_foreground.png";
    let red = [200, 0, 0, 255].repeat(64 * 64);
    std::fs::write(host.at("a.png"), sim_core::frame::encode_rgba(64, 64, &red).unwrap()).unwrap();
    let frame = sim_core::frame::Frame { width: 64, height: 64, rgba: red };
    std::fs::write(host.at("a.jpg"), sim_core::screenshot::encode_jpeg(&frame, 90).unwrap()).unwrap();
    std::fs::write(host.at("a.ttf"), [0, 1, 0, 0]).unwrap();
    let assets =
        json!([{"id": "png", "path": host.at("a.png")}, {"id": "jpg", "path": host.at("a.jpg")}, {"id": "font", "path": host.at("a.ttf")}]);
    for id in ["png", "jpg"] {
        let out = host.stamp(&spec("a"), json!({"assets": assets, "icon": id, "overwrite": true})).unwrap();
        assert_eq!(out["icon"], "asset");
        let image = app_icon::read_png(&host.file(foreground)).unwrap();
        let p = &image.rgba[(216 * app_icon::SIDE + 216) * 4..][..4];
        assert!(p[0] > 190 && p[1] < 12 && p[2] < 12 && p[3] == 255, "{id}: {p:?}");
    }
    let refused = |id: &str| host.stamp(&spec("a"), json!({"assets": assets, "icon": id, "overwrite": true})).unwrap_err();
    assert!(refused("font").contains("a PNG or a JPEG") && refused("logo").contains("has no `logo`"));
    let out = host.stamp(&spec("a"), json!({"label": "新闻", "overwrite": true})).unwrap();
    assert_eq!((&out["icon"], &out["icon_background"]), (&json!("template"), &json!("#F5F5F5")));
    assert_eq!(host.file(foreground), apk_stamp::testing::template_file(foreground));
}

#[test]
fn a_bad_call_says_what_is_wrong_and_writes_nothing() {
    let host = Host::new();
    std::fs::write(host.at("not.apk"), "text").unwrap();
    let mut network = spec("a");
    network["requires"] = json!({"capabilities": ["prototype_nothing_has_this_v1"]});
    let mut google = map_spec();
    google["root"]["backend"] = json!("google");
    for (spec, more, want) in [
        (map_spec(), json!({"template": host.at("none.apk")}), "ondevice/out/android/prototype-app-shell-map-debug.apk"),
        (map_spec(), json!({}), "is the `base` template, which can't show this spec: it lacks prototype_platform_map_v1"),
        (google, json!({"template": host.at("map.apk")}), "it lacks prototype_platform_map_google_v1"),
        (json!(null), json!({}), "missing `spec`"),
        (json!({"id": 3}), json!({}), "invalid spec at"),
        (spec("a"), json!({"path": "out.apk"}), "`path` must be absolute"),
        (spec("a"), json!({"template": "t.apk"}), "`template` must be absolute"),
        (spec("a"), json!({"template": host.at("none.apk")}), "ondevice-build.sh android"),
        (spec("a"), json!({"template": host.at("not.apk")}), "isn't a ZIP"),
        (spec("a"), json!({"path": host.at("template.apk"), "overwrite": true}), "the template itself"),
        (spec("a"), json!({"label": "a\nb"}), "one line"),
        (network, json!({}), "prototype_nothing_has_this_v1"),
    ] {
        let e = host.stamp(&spec, more.clone()).unwrap_err();
        assert!(e.contains(want), "{more}: {e}");
    }
    assert!(!host.at("out.apk").exists());
    // The key isn't made for a call that fails.
    let e = stamp(&host.params(&json!({"id": 3}), json!({})), &|| panic!("made a key")).unwrap_err();
    assert!(e.contains("invalid spec"), "{e}");
}
