//! Which body a recorded device is drawn as.

use std::sync::Arc;

use serde_json::Value;
use sim_body::body::{self, Body, Display};
use sim_core::form_factor::{Density, Fold, FormFactor, Kind, matrix};
use sim_core::platform::Platform;

/// What a recording says of its device, as `core-web`'s `info()` writes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    platform: Option<Platform>,
    form_factor: Option<FormFactor>,
    sub_platform: String,
    /// Pixels, and pixels per point (iOS) or per dp (Android).
    screen: Option<((u32, u32), f64)>,
    /// A foldable's screens by name.
    displays: Vec<(String, (u32, u32))>,
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

fn size(v: &Value) -> Option<(u32, u32)> {
    let side = |k: &str| v[k].as_f64().filter(|n| (1.0..=65_536.0).contains(n)).map(|n| n.round() as u32);
    Some((side("width")?, side("height")?))
}

impl Device {
    /// Reads `info`; what it lacks is left out. None when it is no JSON object.
    pub fn read(info: &str) -> Option<Device> {
        let v: Value = serde_json::from_str(info).ok().filter(Value::is_object)?;
        let screen = &v["screen"];
        Some(Device {
            id: text(&v, "deviceId"),
            name: text(&v, "device"),
            platform: Platform::ALL.into_iter().find(|p| v["platform"] == p.as_str()),
            form_factor: v["formFactor"].as_str().and_then(FormFactor::parse),
            sub_platform: text(&v, "subPlatform"),
            screen: size(screen).map(|px| (px, screen["scale"].as_f64().filter(|s| (0.1..=16.0).contains(s)).unwrap_or(1.0))),
            displays: v["displays"].as_array().into_iter().flatten().filter_map(|d| Some((text(d, "name"), size(d)?))).collect(),
        })
    }

    /// What kind of device it is: its platform with its form factor, or the first one its sub-platform has
    /// (`watchos` is a watch).
    fn kind(&self) -> Option<Kind> {
        if let (Some(platform), Some(form_factor)) = (self.platform, self.form_factor) {
            return Kind::new(platform, form_factor).ok();
        }
        let ours = |k: &Kind| self.platform.is_none_or(|p| p == k.platform) && self.form_factor.is_none_or(|f| f == k.form_factor);
        matrix().into_iter().filter_map(|(.., kind)| kind.ok()).find(|k| k.sub_platform.as_str() == self.sub_platform && ours(k))
    }

    fn display(&self, name: &str) -> Option<(u32, u32)> {
        self.displays.iter().find(|(n, _)| n == name).map(|(_, px)| *px)
    }

    /// Whether `b` can be this device: of its platform, with its screens.
    fn fits(&self, b: &Body) -> bool {
        let screens = self.displays.iter().map(|(_, px)| *px).chain(self.screen.map(|(px, _)| px));
        self.platform.is_none_or(|p| p == b.platform) && screens.into_iter().all(|px| b.shows_scaled(px))
    }

    /// The body it is drawn as: the one simee has for its type, found by its id or its name when the screens agree,
    /// else one made for its kind and its screen. None for a device simee has no body for.
    pub fn body(&self) -> Option<Arc<Body>> {
        // An iOS recording's id is its own, so there the name is what tells the type, unless someone changed it.
        let names = [self.id.clone(), self.name.clone(), self.name.replace(' ', "-"), self.name.replace(' ', "_").to_ascii_lowercase()];
        let row = |name: &String| body::get(name).or_else(|| body::all().iter().find(|b| b.name == *name).cloned());
        if let Some(known) = names.iter().filter(|n| !n.is_empty()).filter_map(row).find(|b| self.fits(b)) {
            return Some(known);
        }
        let kind = self.kind()?;
        let inner = self.display("inner");
        let (px, scale) = match (inner, self.screen) {
            (Some(px), screen) => (px, screen.map_or(1.0, |(_, scale)| scale)),
            (None, screen) => screen?,
        };
        let density = match kind.platform {
            Platform::Ios => Density::Scale(scale.round().max(1.0) as u32),
            Platform::Android => Density::Dpi((scale * 160.0).round().max(1.0) as u32),
        };
        let mut profile = kind.profile().with_screen(px.0, px.1, density);
        if let (Some(fold), Some((w, h))) = (&mut profile.fold, self.display("outer")) {
            *fold = Fold { folded_width: w, folded_height: h, ..*fold };
        }
        body::for_profile(&profile)
    }
}

/// A display's name in the player's interface. A body with one screen has `inner`.
pub fn name(display: Display) -> &'static str {
    if display == Display::Outer { "outer" } else { "inner" }
}

/// `body`'s display of that name.
pub fn display(body: &Body, called: &str) -> Option<Display> {
    body.screens.iter().map(|s| s.display).find(|d| name(*d) == called)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn device(v: &Value) -> Device {
        Device::read(&v.to_string()).expect("an object")
    }

    /// The corpus's two foldables, as `info()` writes them.
    fn duo() -> Value {
        json!({"deviceId": "00000000-0000-0000-0000-000000006295", "device": "iPhone Duo", "platform": "ios", "subPlatform": "ios",
            "formFactor": "foldable", "screen": {"width": 1398, "height": 2034, "scale": 3},
            "displays": [{"name": "outer", "width": 1398, "height": 2034}, {"name": "inner", "width": 2853, "height": 2007}]})
    }

    #[test]
    fn a_known_type_is_found_by_its_id_or_its_name() {
        let pixel = json!({"deviceId": "Pixel_Fold", "device": "Pixel Fold", "platform": "android", "subPlatform": "android",
            "formFactor": "foldable", "screen": {"width": 1080, "height": 2092, "scale": 2.625},
            "displays": [{"name": "outer", "width": 1080, "height": 2092}, {"name": "inner", "width": 2208, "height": 1840}]});
        let phone = json!({"deviceId": "x", "device": "iPhone 17", "platform": "ios"});
        for (v, id) in [(duo(), "iPhone-Duo"), (pixel, "pixel_fold"), (phone, "iPhone-17")] {
            assert_eq!(device(&v).body().expect("a body").id, id);
        }
        // An older recording says little more than the type.
        assert_eq!(device(&json!({"deviceId": "iPhone-17-Pro"})).body().expect("a body").id, "iPhone-17-Pro");
    }

    /// Someone named the phone, or its AVD runs another screen than the type's: the body is made for the screen.
    #[test]
    fn an_unknown_name_and_another_screen_get_a_body_of_their_screen() {
        let mut renamed = duo();
        renamed["device"] = json!("Desk phone");
        let b = device(&renamed).body().expect("a body");
        assert!(b.fold.is_some() && b.shows((2853, 2007)) && b.shows((1398, 2034)), "{b:?}");
        assert_eq!((display(&b, "inner"), display(&b, "outer")), (Some(Display::Inner), Some(Display::Outer)));

        let odd = json!({"deviceId": "pixel_9", "device": "pixel_9", "platform": "android", "formFactor": "phone",
            "screen": {"width": 1000, "height": 1500, "scale": 2.5}});
        let b = device(&odd).body().expect("a body");
        assert!(b.shows((1000, 1500)) && b.fold.is_none(), "{b:?}");
        assert_eq!((display(&b, "inner"), display(&b, "outer")), (Some(Display::Main), None));
        assert_eq!(name(Display::Main), "inner");
    }

    #[test]
    fn a_sub_platform_alone_says_the_kind() {
        let watch = json!({"deviceId": "x", "device": "Wrist", "platform": "ios", "subPlatform": "watchos",
            "screen": {"width": 416, "height": 496, "scale": 2}});
        assert_eq!(device(&watch).body().expect("a body").form_factor, FormFactor::Watch);
    }

    #[test]
    fn what_says_too_little_has_no_body() {
        for v in
            [json!({}), json!({"device": "Desk", "platform": "ios", "formFactor": "phone"}), json!({"screen": {"width": 0, "height": -4}})]
        {
            assert!(device(&v).body().is_none(), "{v}");
        }
        assert!(Device::read("[]").is_none() && Device::read("{").is_none());
        let huge = json!({"platform": "ios", "formFactor": "phone", "screen": {"width": 1e9, "height": 5}});
        assert!(device(&huge).body().is_none());
    }
}
