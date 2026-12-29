//! Form factors: phone, tablet, foldable, watch, tv, auto and vision, which platforms support each,
//! and what a device of each kind looks like (screen, density, shape, fold) and takes as input.
//!
//! A [`Kind`] is a validated (platform, form factor) pair; [`Kind::new`] would reject a combination
//! a platform doesn't offer with the reason, so callers never fall into a silent gap. Today every
//! pair exists: iOS's foldable is the iPhone Duo (iOS 27.1 runtimes on, [`crate::duo`]).

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::platform::{AndroidOs, AppleOs, Platform, SubPlatform};

/// The shape of device a form factor describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormFactor {
    Phone,
    Tablet,
    Foldable,
    Watch,
    Tv,
    Auto,
    Vision,
}

/// Refuses a touch on a simulator with no touch screen (#4857): an Apple TV took a tap as a press
/// that left the app, and a Vision Pro did nothing, both answered ok. `method` is the API's name.
pub fn refuse_touch(method: &str, form_factor: Option<FormFactor>) -> Result<(), String> {
    const TOUCHES: [&str; 8] = ["tap", "swipe", "scroll", "pinch", "multi_touch", "drag_path", "drag_and_drop", "touch"];
    let (device, instead) = match form_factor {
        Some(FormFactor::Tv) => ("Apple TV", "`remote_swipe`, `focus_navigate` or `button`"),
        Some(FormFactor::Vision) => ("Vision Pro", "`vision`"),
        _ => return Ok(()),
    };
    if TOUCHES.contains(&method) {
        Err(format!("`{method}` isn't supported on {device}, which has no touch screen: use {instead}"))
    } else {
        Ok(())
    }
}

impl FormFactor {
    pub const ALL: [FormFactor; 7] = [
        FormFactor::Phone,
        FormFactor::Tablet,
        FormFactor::Foldable,
        FormFactor::Watch,
        FormFactor::Tv,
        FormFactor::Auto,
        FormFactor::Vision,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::Tablet => "tablet",
            Self::Foldable => "foldable",
            Self::Watch => "watch",
            Self::Tv => "tv",
            Self::Auto => "auto",
            Self::Vision => "vision",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Phone => "Phone",
            Self::Tablet => "Tablet",
            Self::Foldable => "Foldable",
            Self::Watch => "Watch",
            Self::Tv => "TV",
            Self::Auto => "Auto",
            Self::Vision => "Vision",
        }
    }

    /// The device a refusal asks for when a feature needs this form factor on `platform` (#4205):
    /// `an iPad`, `a Wear OS watch`.
    pub fn needed_device(self, platform: Platform) -> &'static str {
        match (platform, self) {
            (Platform::Ios, Self::Phone) => "an iPhone",
            (Platform::Ios, Self::Tablet) => "an iPad",
            (Platform::Ios, Self::Foldable) => "an iPhone Duo",
            (Platform::Ios, Self::Watch) => "an Apple Watch",
            (Platform::Ios, Self::Tv) => "an Apple TV",
            (Platform::Ios, Self::Auto) => "a CarPlay head unit",
            (Platform::Ios, Self::Vision) => "an Apple Vision Pro",
            (Platform::Android, Self::Phone) => "a phone",
            (Platform::Android, Self::Tablet) => "a tablet",
            (Platform::Android, Self::Foldable) => "a foldable",
            (Platform::Android, Self::Watch) => "a Wear OS watch",
            (Platform::Android, Self::Tv) => "an Android TV device",
            (Platform::Android, Self::Auto) => "an Android Automotive device",
            (Platform::Android, Self::Vision) => "an Android XR headset",
        }
    }

    /// Parses a machine name (case-insensitive); `car` is accepted for `auto`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.to_ascii_lowercase();
        Self::ALL.into_iter().find(|f| f.as_str() == s).or((s == "car").then_some(Self::Auto))
    }
}

/// A (platform, form factor) pair that no platform offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsupported {
    pub platform: Platform,
    pub form_factor: FormFactor,
    pub reason: &'static str,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} is not supported on {}: {}", self.form_factor.as_str(), self.platform.label(), self.reason)
    }
}

impl std::error::Error for Unsupported {}

/// The sub-platform that offers `form_factor` on `platform`, or why none does.
pub fn sub_platform(platform: Platform, form_factor: FormFactor) -> Result<SubPlatform, Unsupported> {
    use FormFactor as F;
    match (platform, form_factor) {
        (Platform::Ios, F::Phone) => Ok(SubPlatform::Apple(AppleOs::Ios)),
        (Platform::Ios, F::Tablet) => Ok(SubPlatform::Apple(AppleOs::IpadOs)),
        (Platform::Ios, F::Watch) => Ok(SubPlatform::Apple(AppleOs::WatchOs)),
        (Platform::Ios, F::Tv) => Ok(SubPlatform::Apple(AppleOs::TvOs)),
        (Platform::Ios, F::Vision) => Ok(SubPlatform::Apple(AppleOs::VisionOs)),
        (Platform::Ios, F::Auto) => Ok(SubPlatform::Apple(AppleOs::CarPlay)),
        // The iPhone Duo (iOS 27.1 runtimes on): an iPhone, so iOS.
        (Platform::Ios, F::Foldable) => Ok(SubPlatform::Apple(AppleOs::Ios)),
        (Platform::Android, F::Phone | F::Tablet | F::Foldable) => Ok(SubPlatform::Android(AndroidOs::Mobile)),
        (Platform::Android, F::Watch) => Ok(SubPlatform::Android(AndroidOs::WearOs)),
        (Platform::Android, F::Tv) => Ok(SubPlatform::Android(AndroidOs::Tv)),
        (Platform::Android, F::Auto) => Ok(SubPlatform::Android(AndroidOs::Automotive)),
        (Platform::Android, F::Vision) => Ok(SubPlatform::Android(AndroidOs::Xr)),
    }
}

/// A validated (platform, form factor) pair with its sub-platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Kind {
    pub platform: Platform,
    pub form_factor: FormFactor,
    pub sub_platform: SubPlatform,
    /// Whether the device is simulated or a phone on a cable; omitted from JSON when virtual.
    #[serde(default, skip_serializing_if = "Hardware::is_virtual")]
    pub hardware: Hardware,
}

/// What runs a device: a simulator or emulator, or real hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hardware {
    #[default]
    Virtual,
    /// A real device reached over adb (USB or Wi-Fi).
    Physical,
}

impl Hardware {
    /// `virtual` or `physical`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Virtual => "virtual",
            Self::Physical => "physical",
        }
    }

    fn is_virtual(&self) -> bool {
        *self == Self::Virtual
    }
}

impl Kind {
    /// Validates the pair; the device is virtual.
    pub fn new(platform: Platform, form_factor: FormFactor) -> Result<Kind, Unsupported> {
        Ok(Kind { platform, form_factor, sub_platform: sub_platform(platform, form_factor)?, hardware: Hardware::Virtual })
    }

    /// Validates a physical device's pair. Physical devices are Android phones, tablets and
    /// foldables (adb's transport); the other pairs are refused with the reason.
    pub fn physical(platform: Platform, form_factor: FormFactor) -> Result<Kind, Unsupported> {
        let refuse = |reason| Unsupported { platform, form_factor, reason };
        if platform != Platform::Android {
            return Err(refuse("physical devices are reached over adb, so only Android has them (an iPhone on a cable is another path)"));
        }
        match form_factor {
            FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable => {
                Ok(Kind { hardware: Hardware::Physical, ..Kind::new(platform, form_factor)? })
            }
            FormFactor::Tv => Err(refuse("a physical TV is not supported: adb discovery lists phones, tablets and foldables")),
            _ => Err(refuse("physical watches, cars and headsets are not supported: adb discovery lists phones, tablets and foldables")),
        }
    }

    /// `iPadOS · Tablet`, `Wear OS · Watch`, `Android · Foldable`.
    pub fn label(&self) -> String {
        format!("{} · {}", self.sub_platform.label(), self.form_factor.label())
    }

    /// What the device takes as input, most important first.
    pub fn inputs(&self) -> &'static [InputMethod] {
        use InputMethod as I;
        match self.form_factor {
            FormFactor::Phone | FormFactor::Tablet => &[I::Touch, I::Keyboard, I::Buttons],
            FormFactor::Foldable => &[I::Touch, I::Keyboard, I::Buttons, I::Hinge],
            FormFactor::Watch => &[I::Touch, I::Rotary, I::Buttons],
            FormFactor::Tv => &[I::DPad, I::Keyboard],
            FormFactor::Auto => &[I::Touch, I::HeadUnit],
            FormFactor::Vision => &[I::Gaze, I::Pinch, I::Keyboard],
        }
    }

    /// Whether the device takes `input`.
    pub fn accepts(&self, input: InputMethod) -> bool {
        self.inputs().contains(&input)
    }

    /// The reference profile: what a new device of this kind gets unless told otherwise. Real
    /// devices report their own screen ([`Profile::with_screen`]).
    pub fn profile(&self) -> Profile {
        use FormFactor as F;
        let (width, height, density, shape) = match (self.platform, self.form_factor) {
            // simee's AVD defaults: small screens boot markedly faster.
            (Platform::Android, F::Phone) => (720, 1280, Density::Dpi(320), Shape::Rounded),
            (Platform::Android, F::Tablet) => (2560, 1600, Density::Dpi(320), Shape::Rounded),
            (Platform::Android, F::Foldable) => (2208, 1840, Density::Dpi(420), Shape::Rectangle),
            (Platform::Android, F::Watch) => (454, 454, Density::Dpi(320), Shape::Round),
            (Platform::Android, F::Tv) => (1920, 1080, Density::Dpi(320), Shape::Rectangle),
            (Platform::Android, F::Auto) => (1024, 768, Density::Dpi(160), Shape::Rectangle),
            // The SDK's `xr_headset_device` (landscape).
            (Platform::Android, F::Vision) => (2560, 2558, Density::Dpi(240), Shape::Rectangle),
            (Platform::Ios, F::Phone) => (1206, 2622, Density::Scale(3), Shape::Rounded),
            (Platform::Ios, F::Tablet) => (1668, 2420, Density::Scale(2), Shape::Rounded),
            (Platform::Ios, F::Watch) => (416, 496, Density::Scale(2), Shape::Rounded),
            (Platform::Ios, F::Tv) => (1920, 1080, Density::Scale(1), Shape::Rectangle),
            (Platform::Ios, F::Vision) => (2732, 2048, Density::Scale(2), Shape::Rectangle),
            (Platform::Ios, F::Auto) => (800, 480, Density::Scale(2), Shape::Rectangle),
            // The iPhone Duo unfolded: its inner panel as it lies open (`duo::INNER_PX` turned).
            (Platform::Ios, F::Foldable) => (crate::duo::INNER_PX.1, crate::duo::INNER_PX.0, Density::Scale(3), Shape::Rounded),
        };
        let fold = match (self.platform, self.form_factor) {
            // The Pixel Fold, open flat; its cover screen folded.
            (Platform::Android, F::Foldable) => Some(Fold { angle: 180.0, folded_width: 1080, folded_height: 2092 }),
            // The iPhone Duo boots closed, on its outer screen.
            (Platform::Ios, F::Foldable) => {
                let (w, h) = crate::duo::OUTER_PX;
                Some(Fold { angle: crate::duo::CLOSED as f32, folded_width: w, folded_height: h })
            }
            _ => None,
        };
        Profile { kind: *self, width, height, density, shape, fold, inputs: self.inputs().to_vec() }
    }

    /// The reference profile for a new device booting the system image tagged `image_tag`: an
    /// Android XR image tagged `ai-glasses` gets the SDK's display glasses (`ai_glasses_device`)
    /// rather than the headset.
    pub fn image_profile(&self, image_tag: &str) -> Profile {
        let profile = self.profile();
        if self.sub_platform == SubPlatform::Android(AndroidOs::Xr) && is_glasses_tag(image_tag) {
            let (w, h, dpi) = ANDROID_GLASSES_SCREEN;
            return profile.with_screen(w, h, Density::Dpi(dpi));
        }
        profile
    }
}

/// The SDK's display glasses (`ai_glasses_device`, landscape): width, height, dpi.
pub const ANDROID_GLASSES_SCREEN: (u32, u32, u32) = (450, 450, 160);

/// Android XR system image tags: headsets (`google-xr`, `android-xr`, `android-xr-v3-playstore`,
/// `android-xr-preview-playstore`) and glasses (`ai-glasses`).
pub fn is_xr_tag(tag: &str) -> bool {
    tag.starts_with("android-xr") || tag == "google-xr" || is_glasses_tag(tag)
}

/// The AI glasses system image tag (`system-images;android-36;ai-glasses;arm64-v8a`).
pub fn is_glasses_tag(tag: &str) -> bool {
    tag == "ai-glasses"
}

/// Screen density: Android reports dots per inch, Apple a point-to-pixel scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "unit", content = "value", rename_all = "lowercase")]
pub enum Density {
    Dpi(u32),
    Scale(u32),
}

impl Density {
    /// Pixels per density-independent unit: an Android dp (dots per inch over 160) or an Apple
    /// point.
    pub fn scale(self) -> f64 {
        match self {
            Self::Dpi(dpi) => f64::from(dpi) / 160.0,
            Self::Scale(n) => f64::from(n),
        }
    }
}

/// The visible outline of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Rectangle,
    /// Rounded corners (phones, tablets, Apple Watch).
    Rounded,
    /// A circular screen (round Wear OS watches).
    Round,
}

/// How far open a foldable is, by hinge angle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Posture {
    Closed,
    HalfOpened,
    Opened,
}

impl Posture {
    /// The posture for a hinge angle, with the stock emulator's ranges for foldables
    /// (`hw.sensor.hinge_angles_posture_definitions = 0-30, 30-150, 150-180`).
    pub fn from_angle(angle: f32) -> Posture {
        match angle {
            a if a < 30.0 => Self::Closed,
            a if a < 150.0 => Self::HalfOpened,
            _ => Self::Opened,
        }
    }

    /// A representative hinge angle for this posture.
    pub fn angle(self) -> f32 {
        match self {
            Self::Closed => 0.0,
            Self::HalfOpened => 90.0,
            Self::Opened => 180.0,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "closed" => Some(Self::Closed),
            "half-opened" | "half" | "tabletop" => Some(Self::HalfOpened),
            "opened" | "open" | "flat" => Some(Self::Opened),
            _ => None,
        }
    }
}

/// A foldable's hinge: its angle (0 closed, 180 flat) and the outer screen used while folded.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fold {
    pub angle: f32,
    pub folded_width: u32,
    pub folded_height: u32,
}

impl Fold {
    pub fn posture(&self) -> Posture {
        Posture::from_angle(self.angle)
    }
}

/// How a user drives a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputMethod {
    Touch,
    Keyboard,
    /// Hardware buttons (home, power, volume, side).
    Buttons,
    /// The foldable hinge (fold, unfold, half-open).
    Hinge,
    /// Wear OS rotary input / the watchOS Digital Crown.
    Rotary,
    /// TV remote: D-pad and select (the Siri Remote on tvOS).
    #[serde(rename = "dpad")]
    DPad,
    /// Car head-unit controls: rotary controller and hardware keys.
    HeadUnit,
    /// Look at a target: visionOS gaze, Android XR eye tracking.
    Gaze,
    /// Pinch to select: visionOS, Android XR hand tracking.
    Pinch,
}

impl InputMethod {
    /// The form factor a device needs for this input, `None` for an input every device has.
    pub fn needs_form_factor(self) -> Option<FormFactor> {
        match self {
            Self::Touch | Self::Keyboard | Self::Buttons => None,
            Self::Hinge => Some(FormFactor::Foldable),
            Self::Rotary => Some(FormFactor::Watch),
            Self::DPad => Some(FormFactor::Tv),
            Self::HeadUnit => Some(FormFactor::Auto),
            Self::Gaze | Self::Pinch => Some(FormFactor::Vision),
        }
    }

    /// The name each platform uses for this input.
    pub fn label(self, platform: Platform) -> &'static str {
        match (self, platform) {
            (Self::Touch, _) => "Touch",
            (Self::Keyboard, _) => "Keyboard",
            (Self::Buttons, _) => "Hardware buttons",
            (Self::Hinge, _) => "Hinge",
            (Self::Rotary, Platform::Ios) => "Digital Crown",
            (Self::Rotary, Platform::Android) => "Rotary input",
            (Self::DPad, Platform::Ios) => "Siri Remote",
            (Self::DPad, Platform::Android) => "D-pad remote",
            (Self::HeadUnit, Platform::Ios) => "CarPlay head unit",
            (Self::HeadUnit, Platform::Android) => "Automotive head unit",
            (Self::Gaze, Platform::Ios) => "Gaze",
            (Self::Gaze, Platform::Android) => "Eye tracking",
            (Self::Pinch, Platform::Ios) => "Pinch",
            (Self::Pinch, Platform::Android) => "Hand tracking",
        }
    }
}

/// What a device looks like and takes as input. Sizes are pixels in the natural orientation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(flatten)]
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub density: Density,
    pub shape: Shape,
    /// Foldables only.
    pub fold: Option<Fold>,
    pub inputs: Vec<InputMethod>,
}

impl Profile {
    /// This profile with a real device's screen.
    pub fn with_screen(mut self, width: u32, height: u32, density: Density) -> Profile {
        (self.width, self.height, self.density) = (width, height, density);
        self
    }
}

/// Every form factor on every platform: the kind, or why the platform doesn't offer it.
pub fn matrix() -> Vec<(FormFactor, Platform, Result<Kind, Unsupported>)> {
    FormFactor::ALL.into_iter().flat_map(|f| Platform::ALL.map(|p| (f, p, Kind::new(p, f)))).collect()
}

fn last_segment(id: &str) -> String {
    id.rsplit('.').next().unwrap_or(id).to_ascii_lowercase()
}

/// An Apple device's kind, from its simulator device type and runtime identifiers
/// (`com.apple.CoreSimulator.SimDeviceType.iPad-Pro-11-inch-M4`,
/// `com.apple.CoreSimulator.SimRuntime.xrOS-2-0`). The device type decides (iPads run iOS
/// runtimes); the runtime is the fallback. CarPlay is never inferred: it is a display attached to
/// an iPhone, not a device type.
pub fn apple_kind(device_type_id: &str, runtime_id: &str) -> Option<Kind> {
    let ty = last_segment(device_type_id);
    let rt = last_segment(runtime_id);
    let form_factor = if crate::duo::folds(device_type_id) {
        FormFactor::Foldable
    } else if ty.starts_with("ipad") {
        FormFactor::Tablet
    } else if ty.starts_with("iphone") || ty.starts_with("ipod") {
        FormFactor::Phone
    } else if ty.starts_with("apple-watch") || rt.starts_with("watchos") {
        FormFactor::Watch
    } else if ty.starts_with("apple-tv") || rt.starts_with("tvos") {
        FormFactor::Tv
    } else if ty.starts_with("apple-vision") || rt.starts_with("xros") || rt.starts_with("visionos") {
        FormFactor::Vision
    } else if rt.starts_with("ios") {
        FormFactor::Phone
    } else {
        return None;
    };
    Kind::new(Platform::Ios, form_factor).ok()
}

/// An Apple device type's form factor, from its identifier and product family: the iPhone Duo
/// (`...SimDeviceType.iPhone-Duo`) is a foldable, other types follow their family.
pub fn apple_type_form_factor(device_type_id: &str, product_family: &str) -> Option<FormFactor> {
    if crate::duo::folds(device_type_id) { Some(FormFactor::Foldable) } else { apple_family_form_factor(product_family) }
}

/// An Apple device type's form factor, from its product family (`iPhone`, `Apple Watch`, ...).
pub fn apple_family_form_factor(product_family: &str) -> Option<FormFactor> {
    match product_family {
        "iPhone" | "iPod" => Some(FormFactor::Phone),
        "iPad" => Some(FormFactor::Tablet),
        "Apple Watch" => Some(FormFactor::Watch),
        "Apple TV" => Some(FormFactor::Tv),
        "Apple Vision" => Some(FormFactor::Vision),
        _ => None,
    }
}

/// An Android virtual device's profile, from its `config.ini` (`get` looks a key up). The system
/// image tag decides watch, TV, automotive and XR; a hinge sensor (or a `fold` device name) makes
/// a foldable; a smallest width of 600 dp or more (Android's own tablet threshold) makes a tablet.
pub fn android_profile(get: impl Fn(&str) -> Option<String>) -> Profile {
    let flag = |k: &str| get(k).is_some_and(|v| matches!(v.trim(), "yes" | "true"));
    let num = |k: &str, d: u32| get(k).and_then(|v| v.trim().parse().ok()).unwrap_or(d);
    let tags = format!("{},{}", get("tag.id").unwrap_or_default(), get("tag.ids").unwrap_or_default()).to_ascii_lowercase();
    // 16 KB page-size variants (`google-tv-ps16k`, `google_apis_ps16k`) count as their base tag.
    let tags: Vec<&str> = tags.split(',').map(|t| t.trim().trim_end_matches("-ps16k").trim_end_matches("_ps16k")).collect();
    let device = get("hw.device.name").unwrap_or_default().to_ascii_lowercase();
    let (w, h, dpi) = (num("hw.lcd.width", 1080), num("hw.lcd.height", 2400), num("hw.lcd.density", 420).max(1));
    let smallest_dp = w.min(h) * 160 / dpi;
    let form_factor = if tags.iter().any(|t| is_xr_tag(t)) {
        FormFactor::Vision
    } else if tags.iter().any(|t| t.contains("wear")) {
        FormFactor::Watch
    } else if tags.iter().any(|t| t.ends_with("-tv") || *t == "tv") {
        FormFactor::Tv
    } else if tags.iter().any(|t| t.contains("automotive")) {
        FormFactor::Auto
    } else if flag("hw.sensor.hinge") || device.contains("fold") {
        FormFactor::Foldable
    } else if device.contains("tablet") || smallest_dp >= 600 {
        FormFactor::Tablet
    } else {
        FormFactor::Phone
    };
    let kind = Kind::new(Platform::Android, form_factor).unwrap_or(Kind {
        platform: Platform::Android,
        form_factor: FormFactor::Phone,
        hardware: Hardware::Virtual,
        sub_platform: SubPlatform::Android(AndroidOs::Mobile),
    });
    let mut profile = kind.profile().with_screen(w, h, Density::Dpi(dpi));
    if form_factor == FormFactor::Watch {
        profile.shape = if device.contains("square") || device.contains("rect") { Shape::Rectangle } else { Shape::Round };
    }
    if let Some(fold) = &mut profile.fold {
        fold.angle = get("hw.sensor.hinge.defaults").and_then(|v| v.split(',').next()?.trim().parse().ok()).unwrap_or(180.0);
        if let Some(region) = crate::fold::Hinge::from_config(&get).and_then(|h| h.folded) {
            (fold.folded_width, fold.folded_height) = (region.width, region.height);
        }
    }
    profile
}

/// Whether a new device of `form_factor` on `platform` can run `runtime`: an Apple runtime
/// identifier (`com.apple.CoreSimulator.SimRuntime.iOS-26-5`, whose OS must be the form factor's:
/// iOS for phones, tablets and the Duo, watchOS, tvOS, xrOS) or an Android system image
/// (`system-images;android-36;google_apis;arm64-v8a`, whose tag decides watch, TV, automotive and
/// XR, as [`android_profile`] reads it; phones, tablets and foldables share the mobile images, as
/// `create` allows). What a "new device" form offers as runtimes for a device type.
pub fn runtime_fits(platform: Platform, form_factor: FormFactor, runtime: &str) -> bool {
    match platform {
        Platform::Ios => {
            let os = runtime.rsplit('.').next().unwrap_or(runtime).split('-').next().unwrap_or_default();
            let want: &[&str] = match form_factor {
                FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable | FormFactor::Auto => &["iOS"],
                FormFactor::Watch => &["watchOS"],
                FormFactor::Tv => &["tvOS"],
                FormFactor::Vision => &["xrOS", "visionOS"],
            };
            want.contains(&os)
        }
        Platform::Android => {
            let tag = runtime.split(';').nth(2).unwrap_or_default().to_owned();
            let image = android_profile(|k| (k == "tag.id").then(|| tag.clone())).kind.form_factor;
            let mobile = |f: FormFactor| matches!(f, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable);
            image == form_factor || (mobile(image) && mobile(form_factor))
        }
    }
}

/// An Apple OS name, lowercased, under the name runtimes are listed by: identifiers say `xrOS`
/// where runtime names say `visionOS` ([`runtime_fits`] accepts both).
pub fn apple_os_alias(os: &str) -> String {
    let os = os.to_ascii_lowercase();
    if os == "xros" { "visionos".to_owned() } else { os }
}

/// The hardware profile (the SDK's `ai_glasses_device`) that only an `ai-glasses` image boots.
pub const ANDROID_GLASSES_DEVICE: &str = "ai_glasses_device";

/// [`runtime_fits`] for a chosen hardware profile too: Android XR has two (the headset and the
/// display glasses) whose images differ by tag, so the glasses profile takes only `ai-glasses`
/// images and the headset anything else XR. Every other profile fits what its form factor does.
pub fn runtime_fits_profile(platform: Platform, form_factor: FormFactor, profile: &str, runtime: &str) -> bool {
    if !runtime_fits(platform, form_factor, runtime) {
        return false;
    }
    if platform == Platform::Android && form_factor == FormFactor::Vision {
        let tag = runtime.split(';').nth(2).unwrap_or_default();
        return (profile == ANDROID_GLASSES_DEVICE) == is_glasses_tag(tag);
    }
    // The iPhone Duo exists on iOS 27.1 runtimes and later only.
    if platform == Platform::Ios && crate::duo::folds(profile) {
        return crate::duo::runtime_has_duo(runtime);
    }
    true
}

/// The ABI the host's own system images use (`arm64-v8a` on Apple silicon and arm64 Linux).
pub fn host_abi() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64-v8a" } else { "x86_64" }
}

/// Orders runtimes oldest to newest, so the last is the one to prefer. An Android image ranks by
/// whether its ABI is `host_abi` first (an image the host can't run natively is last resort),
/// then its API level, then its tag; an Apple runtime by its version. Numbers compare as numbers
/// (`iOS-9-0` before `iOS-26-5`, `android-9` before `android-36`); a codename such as
/// `android-Baklava` is newer than any number.
pub fn runtime_order(platform: Platform, a: &str, b: &str, host_abi: &str) -> std::cmp::Ordering {
    fn numbers(s: &str) -> Vec<u64> {
        s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|p| !p.is_empty()).map(|p| p.parse().unwrap_or(u64::MAX)).collect()
    }
    let key = |r: &str| -> (bool, Vec<u64>, String) {
        match platform {
            Platform::Android => {
                let mut parts = r.split(';');
                let api = parts.nth(1).unwrap_or_default().trim_start_matches("android-");
                let (tag, abi) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
                (abi == host_abi, numbers(api), tag.to_owned())
            }
            Platform::Ios => (true, numbers(r.rsplit('.').next().unwrap_or(r).split_once('-').map_or("", |(_, v)| v)), String::new()),
        }
    };
    key(a).cmp(&key(b)).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn a_refusal_names_the_device_a_feature_needs() {
        let needs = |input: InputMethod, platform| input.needs_form_factor().map(|f| f.needed_device(platform));
        assert_eq!(needs(InputMethod::Hinge, Platform::Android), Some("a foldable"));
        assert_eq!(needs(InputMethod::Rotary, Platform::Android), Some("a Wear OS watch"));
        assert_eq!(needs(InputMethod::Rotary, Platform::Ios), Some("an Apple Watch"));
        assert_eq!(FormFactor::Tablet.needed_device(Platform::Ios), "an iPad");
        // Inputs every device has name no form factor.
        for input in [InputMethod::Touch, InputMethod::Keyboard, InputMethod::Buttons] {
            assert_eq!(input.needs_form_factor(), None, "{input:?}");
        }
        // Every other input's device is one that offers it.
        for f in FormFactor::ALL {
            for platform in [Platform::Android, Platform::Ios] {
                assert!(f.needed_device(platform).starts_with("a"), "{f:?} {platform:?}");
            }
        }
    }

    #[test]
    fn physical_kinds_validate() {
        for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable] {
            let k = Kind::physical(Platform::Android, f).expect("physical");
            assert_eq!((k.hardware, k.form_factor), (Hardware::Physical, f));
            assert_eq!(Kind::new(Platform::Android, f).expect("virtual").hardware, Hardware::Virtual);
        }
        let tv = Kind::physical(Platform::Android, FormFactor::Tv).expect_err("tv");
        assert!(tv.reason.contains("TV"), "{tv}");
        assert!(Kind::physical(Platform::Android, FormFactor::Watch).is_err());
        assert!(Kind::physical(Platform::Ios, FormFactor::Phone).is_err());
    }

    #[test]
    fn hardware_serializes_only_when_physical() {
        let virt = serde_json::to_value(Kind::new(Platform::Android, FormFactor::Phone).expect("ok")).expect("ok");
        assert!(virt.get("hardware").is_none());
        let phys = serde_json::to_value(Kind::physical(Platform::Android, FormFactor::Phone).expect("ok")).expect("ok");
        assert_eq!(phys["hardware"], "physical");
        let back: Kind = serde_json::from_value(virt).expect("ok");
        assert_eq!(back.hardware, Hardware::Virtual);
    }

    #[test]
    fn a_density_scales_dp_and_points_to_pixels() {
        assert_eq!(Density::Dpi(420).scale(), 2.625);
        assert_eq!(Density::Dpi(160).scale(), 1.0);
        assert_eq!(Density::Scale(3).scale(), 3.0);
    }

    #[test]
    fn every_supported_pair_has_the_right_sub_platform() {
        let expect = [
            (FormFactor::Phone, Platform::Ios, Some("ios")),
            (FormFactor::Tablet, Platform::Ios, Some("ipados")),
            (FormFactor::Foldable, Platform::Ios, Some("ios")),
            (FormFactor::Watch, Platform::Ios, Some("watchos")),
            (FormFactor::Tv, Platform::Ios, Some("tvos")),
            (FormFactor::Auto, Platform::Ios, Some("carplay")),
            (FormFactor::Vision, Platform::Ios, Some("visionos")),
            (FormFactor::Phone, Platform::Android, Some("android")),
            (FormFactor::Tablet, Platform::Android, Some("android")),
            (FormFactor::Foldable, Platform::Android, Some("android")),
            (FormFactor::Watch, Platform::Android, Some("wearos")),
            (FormFactor::Tv, Platform::Android, Some("androidtv")),
            (FormFactor::Auto, Platform::Android, Some("automotive")),
            (FormFactor::Vision, Platform::Android, Some("androidxr")),
        ];
        for (f, p, sub) in expect {
            assert_eq!(Kind::new(p, f).ok().map(|k| k.sub_platform.as_str()), sub, "{f:?} on {p:?}");
        }
        assert_eq!(matrix().len(), 14);
        // Every form factor exists on both platforms (the iPhone Duo is iOS's foldable).
        assert!(matrix().iter().all(|(.., k)| k.is_ok()));
        assert_eq!(Kind::new(Platform::Android, FormFactor::Vision).map(|k| k.label()), Ok("Android XR · Vision".to_owned()));
        assert_eq!(Kind::new(Platform::Ios, FormFactor::Foldable).map(|k| k.label()), Ok("iOS · Foldable".to_owned()));
    }

    #[test]
    fn unsupported_pairs_say_why() {
        let e = Unsupported { platform: Platform::Ios, form_factor: FormFactor::Auto, reason: "a reason" };
        assert_eq!(e.to_string(), "auto is not supported on iOS: a reason");
    }

    #[test]
    fn the_iphone_duo_is_ios_s_foldable() {
        let duo = Kind::new(Platform::Ios, FormFactor::Foldable).expect("duo").profile();
        assert_eq!((duo.width, duo.height, duo.density, duo.shape), (2853, 2007, Density::Scale(3), Shape::Rounded));
        let fold = duo.fold.expect("a hinge");
        assert_eq!((fold.folded_width, fold.folded_height, fold.posture()), (1398, 2034, Posture::Closed));
        assert!(duo.inputs.contains(&InputMethod::Hinge));
        let dt = "com.apple.CoreSimulator.SimDeviceType.";
        let k = apple_kind(&format!("{dt}iPhone-Duo"), "com.apple.CoreSimulator.SimRuntime.iOS-27-1").expect("kind");
        assert_eq!((k.form_factor, k.sub_platform.as_str()), (FormFactor::Foldable, "ios"));
        assert_eq!(apple_type_form_factor(&format!("{dt}iPhone-Duo"), "iPhone"), Some(FormFactor::Foldable));
        assert_eq!(apple_type_form_factor(&format!("{dt}iPhone-17"), "iPhone"), Some(FormFactor::Phone));
    }

    #[test]
    fn touches_are_refused_where_there_is_no_touch_screen() {
        for method in ["tap", "swipe", "touch", "drag_and_drop"] {
            let tv = refuse_touch(method, Some(FormFactor::Tv)).expect_err("a TV");
            assert!(tv.contains("no touch screen") && tv.contains("`remote_swipe`"), "{tv}");
            assert!(refuse_touch(method, Some(FormFactor::Vision)).expect_err("a headset").contains("`vision`"));
            assert_eq!(refuse_touch(method, Some(FormFactor::Watch)), Ok(()));
            assert_eq!(refuse_touch(method, None), Ok(()));
        }
        assert_eq!(refuse_touch("remote_swipe", Some(FormFactor::Tv)), Ok(()));
    }

    #[test]
    fn form_factor_names_round_trip() {
        for f in FormFactor::ALL {
            assert_eq!(FormFactor::parse(f.as_str()), Some(f));
            assert_eq!(serde_json::to_value(f).expect("json"), f.as_str());
        }
        assert_eq!(FormFactor::parse("CAR"), Some(FormFactor::Auto));
        assert_eq!(FormFactor::parse("laptop"), None);
    }

    #[test]
    fn profiles_carry_shape_fold_and_inputs() {
        let watch = Kind::new(Platform::Android, FormFactor::Watch).expect("wear").profile();
        assert_eq!((watch.shape, watch.density), (Shape::Round, Density::Dpi(320)));
        assert!(watch.inputs.contains(&InputMethod::Rotary));
        let fold = Kind::new(Platform::Android, FormFactor::Foldable).expect("fold").profile();
        assert_eq!(fold.fold.map(|f| f.posture()), Some(Posture::Opened));
        assert!(Kind::new(Platform::Android, FormFactor::Foldable).expect("fold").accepts(InputMethod::Hinge));
        assert!(!Kind::new(Platform::Ios, FormFactor::Phone).expect("phone").accepts(InputMethod::Hinge));
        let tv = Kind::new(Platform::Ios, FormFactor::Tv).expect("tv");
        assert_eq!(tv.inputs()[0].label(Platform::Ios), "Siri Remote");
        assert_eq!(InputMethod::Rotary.label(Platform::Ios), "Digital Crown");
        assert_eq!(Kind::new(Platform::Ios, FormFactor::Auto).expect("carplay").label(), "CarPlay · Auto");
        for (_, _, kind) in matrix() {
            let Ok(kind) = kind else { continue };
            let p = kind.profile();
            assert!(p.width > 0 && p.height > 0, "{kind:?}");
            assert_eq!(p.fold.is_some(), kind.form_factor == FormFactor::Foldable);
        }
        let json = serde_json::to_value(&fold).expect("json");
        assert_eq!(json["form_factor"], "foldable");
        assert_eq!(json["sub_platform"], "android");
        assert_eq!(json["density"], serde_json::json!({"unit": "dpi", "value": 420}));
        assert_eq!(json["inputs"][3], "hinge");
    }

    #[test]
    fn postures_follow_the_stock_hinge_ranges() {
        assert_eq!(Posture::from_angle(0.0), Posture::Closed);
        assert_eq!(Posture::from_angle(29.9), Posture::Closed);
        assert_eq!(Posture::from_angle(30.0), Posture::HalfOpened);
        assert_eq!(Posture::from_angle(149.0), Posture::HalfOpened);
        assert_eq!(Posture::from_angle(180.0), Posture::Opened);
        for p in [Posture::Closed, Posture::HalfOpened, Posture::Opened] {
            assert_eq!(Posture::from_angle(p.angle()), p);
        }
        assert_eq!(Posture::parse("tabletop"), Some(Posture::HalfOpened));
    }

    #[test]
    fn apple_kinds_come_from_device_type_then_runtime() {
        let k = |ty: &str, rt: &str| apple_kind(ty, rt).map(|k| (k.form_factor, k.sub_platform.as_str()));
        let dt = "com.apple.CoreSimulator.SimDeviceType.";
        let rt = "com.apple.CoreSimulator.SimRuntime.";
        assert_eq!(k(&format!("{dt}iPhone-17"), &format!("{rt}iOS-26-5")), Some((FormFactor::Phone, "ios")));
        assert_eq!(k(&format!("{dt}iPad-Pro-11-inch-M4"), &format!("{rt}iOS-26-5")), Some((FormFactor::Tablet, "ipados")));
        assert_eq!(k(&format!("{dt}Apple-Watch-Series-10-46mm"), &format!("{rt}watchOS-26-0")), Some((FormFactor::Watch, "watchos")));
        assert_eq!(k(&format!("{dt}Apple-TV-4K-3rd-generation-4K"), &format!("{rt}tvOS-26-0")), Some((FormFactor::Tv, "tvos")));
        assert_eq!(k(&format!("{dt}Apple-Vision-Pro"), &format!("{rt}xrOS-26-0")), Some((FormFactor::Vision, "visionos")));
        assert_eq!(k("custom", &format!("{rt}watchOS-11-0")), Some((FormFactor::Watch, "watchos")));
        assert_eq!(k("custom", "weird"), None);
        assert_eq!(apple_family_form_factor("Apple Vision"), Some(FormFactor::Vision));
        assert_eq!(apple_family_form_factor("Mac"), None);
    }

    fn avd(pairs: &[(&str, &str)]) -> Profile {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        android_profile(|k| map.get(k).cloned())
    }

    #[test]
    fn android_kinds_come_from_the_avd_config() {
        let phone = avd(&[("tag.id", "google_apis"), ("hw.lcd.width", "720"), ("hw.lcd.height", "1280"), ("hw.lcd.density", "320")]);
        assert_eq!((phone.kind.form_factor, phone.width, phone.density), (FormFactor::Phone, 720, Density::Dpi(320)));
        // 1600 px at 320 dpi is 800 dp: a tablet by Android's own threshold.
        let tablet = avd(&[("tag.id", "google_apis"), ("hw.lcd.width", "1600"), ("hw.lcd.height", "2560"), ("hw.lcd.density", "320")]);
        assert_eq!(tablet.kind.form_factor, FormFactor::Tablet);
        let fold = avd(&[("tag.id", "google_apis"), ("hw.sensor.hinge", "yes"), ("hw.sensor.hinge.defaults", "90")]);
        assert_eq!((fold.kind.form_factor, fold.fold.map(|f| f.posture())), (FormFactor::Foldable, Some(Posture::HalfOpened)));
        assert_eq!(avd(&[("hw.device.name", "pixel_fold")]).kind.form_factor, FormFactor::Foldable);
        let duo = avd(&[
            ("hw.sensor.hinge", "yes"),
            ("hw.displayRegion.0.1.xOffset", "0"),
            ("hw.displayRegion.0.1.yOffset", "0"),
            ("hw.displayRegion.0.1.width", "1350"),
            ("hw.displayRegion.0.1.height", "1800"),
        ]);
        assert_eq!(duo.fold.map(|f| (f.folded_width, f.folded_height)), Some((1350, 1800)), "the folded region comes from the AVD");
        let wear = avd(&[("tag.id", "android-wear"), ("hw.device.name", "wearos_large_round")]);
        assert_eq!((wear.kind.sub_platform.as_str(), wear.shape), ("wearos", Shape::Round));
        assert_eq!(avd(&[("tag.id", "android-wear"), ("hw.device.name", "wearos_square")]).shape, Shape::Rectangle);
        assert_eq!(avd(&[("tag.id", "google-tv")]).kind.sub_platform.as_str(), "androidtv");
        assert_eq!(avd(&[("tag.id", "android-tv")]).kind.form_factor, FormFactor::Tv);
        assert_eq!(avd(&[("tag.ids", "android-automotive-playstore")]).kind.sub_platform.as_str(), "automotive");
        assert_eq!(avd(&[]).kind.form_factor, FormFactor::Phone);
        // Tags auto-mobile recognizes: signed and China Wear OS images, 16 KB page-size Google TV.
        assert_eq!(avd(&[("tag.id", "android-wear-signed")]).kind.form_factor, FormFactor::Watch);
        assert_eq!(avd(&[("tag.id", "android-wear-cn")]).kind.form_factor, FormFactor::Watch);
        assert_eq!(avd(&[("tag.id", "google-tv-ps16k")]).kind.form_factor, FormFactor::Tv);
        assert_eq!(avd(&[("tag.id", "google_apis_ps16k")]).kind.form_factor, FormFactor::Phone);
    }

    #[test]
    fn android_xr_images_are_vision_devices() {
        // What avdmanager writes for the SDK's XR headset, and the image directory tags simee and
        // simee write (`google-xr`, `android-xr-v3-playstore`, `android-xr-preview-playstore`).
        let headset = avd(&[
            ("tag.id", "android-xr"),
            ("tag.ids", "android-xr,google_apis_playstore"),
            ("hw.device.name", "xr_headset_device"),
            ("hw.lcd.width", "2560"),
            ("hw.lcd.height", "2558"),
            ("hw.lcd.density", "240"),
        ]);
        assert_eq!((headset.kind.form_factor, headset.kind.sub_platform.as_str()), (FormFactor::Vision, "androidxr"));
        assert_eq!((headset.width, headset.height, headset.density), (2560, 2558, Density::Dpi(240)));
        for tag in ["google-xr", "android-xr-v3-playstore", "android-xr-preview-playstore", "ai-glasses"] {
            assert_eq!(avd(&[("tag.id", tag)]).kind.label(), "Android XR · Vision", "{tag}");
        }
        assert!(!is_xr_tag("google_apis_playstore") && !is_glasses_tag("google-xr"));
    }

    #[test]
    fn android_xr_profiles_and_inputs() {
        let xr = Kind::new(Platform::Android, FormFactor::Vision).expect("Android XR");
        let headset = xr.profile();
        assert_eq!((headset.width, headset.height, headset.density, headset.shape), (2560, 2558, Density::Dpi(240), Shape::Rectangle));
        assert_eq!(xr.image_profile("google-xr"), headset);
        let glasses = xr.image_profile("ai-glasses");
        assert_eq!((glasses.width, glasses.height, glasses.density), (450, 450, Density::Dpi(160)));
        // Only Android XR has glasses; other kinds ignore the tag.
        let phone = Kind::new(Platform::Android, FormFactor::Phone).expect("phone");
        assert_eq!(phone.image_profile("ai-glasses"), phone.profile());
        let labels: Vec<&str> = xr.inputs().iter().map(|i| i.label(Platform::Android)).collect();
        assert_eq!(labels, ["Eye tracking", "Hand tracking", "Keyboard"]);
        let vision = Kind::new(Platform::Ios, FormFactor::Vision).expect("visionOS");
        assert_eq!(vision.inputs().iter().map(|i| i.label(Platform::Ios)).collect::<Vec<_>>(), ["Gaze", "Pinch", "Keyboard"]);
    }

    /// A new device's runtimes: an Apple device type's own OS, an Android image whose tag boots
    /// its form factor (the mobile ones shared).
    #[test]
    fn runtimes_fit_the_form_factor_they_boot() {
        let ios = "com.apple.CoreSimulator.SimRuntime.iOS-26-5";
        let watch = "com.apple.CoreSimulator.SimRuntime.watchOS-26-0";
        let xr = "com.apple.CoreSimulator.SimRuntime.xrOS-26-0";
        assert!(runtime_fits(Platform::Ios, FormFactor::Phone, ios) && runtime_fits(Platform::Ios, FormFactor::Tablet, ios));
        assert!(!runtime_fits(Platform::Ios, FormFactor::Phone, watch));
        assert!(runtime_fits(Platform::Ios, FormFactor::Watch, watch) && !runtime_fits(Platform::Ios, FormFactor::Watch, ios));
        assert!(runtime_fits(Platform::Ios, FormFactor::Vision, xr));
        let apis = "system-images;android-36;google_apis;arm64-v8a";
        let wear = "system-images;android-34;android-wear;arm64-v8a";
        let tv = "system-images;android-34;google-tv;arm64-v8a";
        for f in [FormFactor::Phone, FormFactor::Tablet, FormFactor::Foldable] {
            assert!(runtime_fits(Platform::Android, f, apis), "{f:?}");
            assert!(!runtime_fits(Platform::Android, f, wear) && !runtime_fits(Platform::Android, f, tv), "{f:?}");
        }
        assert!(runtime_fits(Platform::Android, FormFactor::Watch, wear) && !runtime_fits(Platform::Android, FormFactor::Watch, apis));
        assert!(runtime_fits(Platform::Android, FormFactor::Tv, tv));
    }

    #[test]
    fn the_xr_profile_picks_its_images() {
        let headset = "system-images;android-36;android-xr;arm64-v8a";
        let glasses = "system-images;android-36;ai-glasses;arm64-v8a";
        let apis = "system-images;android-36;google_apis;arm64-v8a";
        let fits = |profile, image| runtime_fits_profile(Platform::Android, FormFactor::Vision, profile, image);
        assert!(fits("xr_headset_device", headset) && !fits("xr_headset_device", glasses));
        assert!(fits(ANDROID_GLASSES_DEVICE, glasses) && !fits(ANDROID_GLASSES_DEVICE, headset));
        assert!(!fits("xr_headset_device", apis), "the form factor still decides first");
        // Neighbors: other profiles follow their form factor.
        assert!(runtime_fits_profile(Platform::Android, FormFactor::Foldable, "pixel_fold", apis));
        assert!(!runtime_fits_profile(Platform::Android, FormFactor::Foldable, "pixel_fold", glasses));
    }

    #[test]
    fn newest_prefers_the_host_abi_then_the_api_then_the_tag() {
        use std::cmp::Ordering::Less;
        let img = |api: &str, tag: &str, abi: &str| format!("system-images;android-{api};{tag};{abi}");
        let order = |a: &str, b: &str| runtime_order(Platform::Android, a, b, "arm64-v8a");
        // x86_64 sorts after arm64-v8a alphabetically, but isn't the host's.
        assert_eq!(order(&img("36", "google_apis", "x86_64"), &img("34", "google_apis", "arm64-v8a")), Less);
        assert_eq!(order(&img("9", "google_apis", "arm64-v8a"), &img("36", "google_apis", "arm64-v8a")), Less, "9 < 36");
        assert_eq!(order(&img("35", "google_apis", "arm64-v8a"), &img("36", "aosp", "arm64-v8a")), Less);
        assert_eq!(order(&img("36", "aosp", "arm64-v8a"), &img("36", "google_apis", "arm64-v8a")), Less, "then the tag");
        assert_eq!(order(&img("36", "google_apis", "arm64-v8a"), &img("Baklava", "google_apis", "arm64-v8a")), Less);
        let ios = |v: &str| format!("com.apple.CoreSimulator.SimRuntime.iOS-{v}");
        assert_eq!(runtime_order(Platform::Ios, &ios("9-0"), &ios("26-5"), "x86_64"), Less);
        assert_eq!(runtime_order(Platform::Ios, &ios("26-5"), &ios("27-0"), "x86_64"), Less);
    }
}
