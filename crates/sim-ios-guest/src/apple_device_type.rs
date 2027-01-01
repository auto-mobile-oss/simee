//! The newest iPhone or iPad a runtime supports: what a pool that autostarts "a phone on iOS
//! 26.5" needs when it names no device type (#3794). Pure: it works over the runtimes and device
//! types simctl lists, so the answer doesn't depend on the order Xcode lists them in.

use std::cmp::Reverse;

use sim_core::device::{DeviceTypeInfo, RuntimeInfo, runtime_runs};
use sim_core::form_factor::{FormFactor, apple_type_form_factor};

/// A device type's hardware generation and variant, from its model identifier (`iPhone18,1` is
/// `(18, 1)`); `None` for anything but an iPhone or iPad model.
pub fn hardware_rank(model: &str) -> Option<(u32, u32)> {
    let rest = model.strip_prefix("iPhone").or_else(|| model.strip_prefix("iPad"))?;
    let (major, minor) = rest.split_once(',')?;
    let number = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten();
    Some((number(major)?, number(minor)?))
}

/// The newest device type of `form_factor` that the runtime `runtime` (an identifier) runs, or
/// `None` when the runtime is missing, unavailable, or runs none (iOS 27.1 lists only the iPhone
/// Duo, so it has no phone).
///
/// Preference: the highest generation, then the lowest variant (`iPhone18,1`, the Pro, beats
/// `iPhone18,2`, the Pro Max), then the shorter name, then the lower identifier. A type whose model
/// doesn't parse ranks below every one that does and is ordered by the same last two rules, so the
/// result never depends on list order (AutoMobile takes the last of them in list order instead).
/// iPods are left out; the Duo is only a foldable.
pub fn newest<'a>(
    runtime: &str,
    runtimes: &[RuntimeInfo],
    types: &'a [DeviceTypeInfo],
    form_factor: FormFactor,
) -> Option<&'a DeviceTypeInfo> {
    let r = runtimes.iter().find(|r| r.identifier == runtime && r.available)?;
    types
        .iter()
        .filter(|t| t.platform == r.platform && t.product_family != "iPod" && !t.model.starts_with("iPod"))
        .filter(|t| apple_type_form_factor(&t.identifier, &t.product_family) == Some(form_factor))
        .filter(|t| runtime_runs(r, Some(&t.identifier)))
        .max_by_key(|t| {
            (hardware_rank(&t.model).map(|(major, minor)| (major, Reverse(minor))), Reverse(t.name.len()), Reverse(&t.identifier))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use sim_core::platform::Platform;

    const DEVICE_TYPES: &str = include_str!("../testdata/apple-device-type/xcode-26.6-devicetypes.json");
    const RUNTIMES: &str = include_str!("../testdata/apple-device-type/xcode-26.6-runtimes.json");
    const PREFIX: &str = "com.apple.CoreSimulator.SimDeviceType.";

    fn text(v: &Value, key: &str) -> String {
        v[key].as_str().unwrap_or_default().to_owned()
    }

    fn device_type(id: &str, name: &str, family: &str, model: &str) -> DeviceTypeInfo {
        DeviceTypeInfo {
            identifier: id.to_owned(),
            name: name.to_owned(),
            model: model.to_owned(),
            product_family: family.to_owned(),
            screen_width: 0.0,
            screen_height: 0.0,
            screen_scale: 0.0,
            platform: Platform::Ios,
            form_factor: apple_type_form_factor(id, family),
        }
    }

    /// The simctl capture, as the types `newest` works over (it has no screen sizes).
    fn captured_types() -> Vec<DeviceTypeInfo> {
        let json: Value = serde_json::from_str(DEVICE_TYPES).expect("device types capture");
        json["devicetypes"]
            .as_array()
            .expect("devicetypes")
            .iter()
            .map(|t| device_type(&text(t, "identifier"), &text(t, "name"), &text(t, "productFamily"), &text(t, "modelIdentifier")))
            .collect()
    }

    fn captured_runtimes() -> Vec<RuntimeInfo> {
        let json: Value = serde_json::from_str(RUNTIMES).expect("runtimes capture");
        json["runtimes"]
            .as_array()
            .expect("runtimes")
            .iter()
            .map(|r| RuntimeInfo {
                identifier: text(r, "identifier"),
                name: text(r, "name"),
                version: text(r, "version"),
                build: text(r, "buildversion"),
                available: r["isAvailable"].as_bool().unwrap_or(false),
                platform: Platform::Ios,
                availability_error: None,
                availability_fix: None,
                supported_device_types: r["supportedDeviceTypes"]
                    .as_array()
                    .map(|a| a.iter().map(|t| text(t, "identifier")).collect())
                    .unwrap_or_default(),
            })
            .collect()
    }

    fn runtime(version: &str) -> String {
        format!("com.apple.CoreSimulator.SimRuntime.iOS-{version}")
    }

    /// The oracle's expected table: (runtime, phone, tablet).
    const EXPECTED: [(&str, Option<&str>, Option<&str>); 8] = [
        ("16-4", Some("iPhone-14-Pro"), Some("iPad-mini-6th-generation")),
        ("17-5", Some("iPhone-15-Pro"), Some("iPad-Pro-11-inch-M4-8GB")),
        ("18-0", Some("iPhone-16-Pro"), Some("iPad-Pro-11-inch-M4-8GB")),
        ("18-6", Some("iPhone-16-Pro"), Some("iPad-mini-A17-Pro")),
        ("26-2", Some("iPhone-17-Pro"), Some("iPad-Pro-11-inch-M5-12GB")),
        ("26-5", Some("iPhone-17-Pro"), Some("iPad-Pro-11-inch-M5-12GB")),
        ("27-0", Some("iPhone-18-Pro"), Some("iPad-Pro-11-inch-M5-12GB")),
        ("27-1", None, None),
    ];

    fn check_table(types: &[DeviceTypeInfo]) {
        let runtimes = captured_runtimes();
        for (version, phone, tablet) in EXPECTED {
            for (ff, want) in [(FormFactor::Phone, phone), (FormFactor::Tablet, tablet)] {
                let got = newest(&runtime(version), &runtimes, types, ff).map(|t| t.identifier.clone());
                assert_eq!(got, want.map(|s| format!("{PREFIX}{s}")), "iOS {version} {ff:?}");
            }
        }
    }

    #[test]
    fn the_captured_table() {
        check_table(&captured_types());
    }

    #[test]
    fn the_same_answers_in_any_order() {
        let mut types = captured_types();
        types.reverse();
        check_table(&types);
        // A fixed shuffle: alternate the two halves of the identifier-sorted list.
        types.sort_by(|a, b| a.identifier.cmp(&b.identifier));
        let half = types.len().div_ceil(2);
        let (lo, hi) = types.split_at(half);
        let mixed: Vec<DeviceTypeInfo> =
            lo.iter().zip(hi.iter().chain(std::iter::repeat(&lo[0]))).flat_map(|(a, b)| [b.clone(), a.clone()]).take(types.len()).collect();
        assert_eq!(mixed.len(), types.len());
        check_table(&mixed);
    }

    #[test]
    fn the_duo_is_a_foldable_and_ios_27_1_runs_nothing_else() {
        let (types, runtimes) = (captured_types(), captured_runtimes());
        let duo = newest(&runtime("27-1"), &runtimes, &types, FormFactor::Foldable).map(|t| t.identifier.as_str());
        assert_eq!(duo, Some("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo"));
        assert!(newest(&runtime("26-5"), &runtimes, &types, FormFactor::Foldable).is_none());
    }

    #[test]
    fn newer_ipad_pro_replaces_the_old_one() {
        let (types, runtimes) = (captured_types(), captured_runtimes());
        let t = newest(&runtime("26-5"), &runtimes, &types, FormFactor::Tablet).expect("a tablet");
        assert_eq!(t.name, "iPad Pro 11-inch (M5)");
        assert!(hardware_rank(&t.model).is_some_and(|(major, _)| major >= 17));
    }

    #[test]
    fn ranks_by_generation_then_lowest_variant() {
        assert_eq!(hardware_rank("iPhone18,1"), Some((18, 1)));
        assert_eq!(hardware_rank("iPad17,3"), Some((17, 3)));
        for bad in ["", "iPod9,1", "iPhone", "iPhone18", "iPhone,1", "iPhone18,x", "iPhone18,1,2", "iPhone+1,2", "Watch7,1"] {
            assert_eq!(hardware_rank(bad), None, "{bad}");
        }
        let types = [
            device_type("t.Max", "iPhone 17 Pro Max", "iPhone", "iPhone18,2"),
            device_type("t.Pro", "iPhone 17 Pro", "iPhone", "iPhone18,1"),
        ];
        assert_eq!(pick(&types, FormFactor::Phone).as_deref(), Some("t.Pro"));
    }

    fn open_runtime() -> (String, Vec<RuntimeInfo>) {
        let id = runtime("26-5");
        let r = RuntimeInfo { identifier: id.clone(), supported_device_types: vec![], ..captured_runtimes()[0].clone() };
        (id, vec![r])
    }

    fn pick(types: &[DeviceTypeInfo], ff: FormFactor) -> Option<String> {
        let (id, runtimes) = open_runtime();
        newest(&id, &runtimes, types, ff).map(|t| t.identifier.clone())
    }

    #[test]
    fn ties_go_to_the_shorter_name_then_the_lower_identifier() {
        let types = [
            device_type("t.B", "Pro", "iPhone", "iPhone18,1"),
            device_type("t.A", "Pro", "iPhone", "iPhone18,1"),
            device_type("t.C", "Pro (16GB)", "iPhone", "iPhone18,1"),
        ];
        let mut reversed = types.clone();
        reversed.reverse();
        assert_eq!(pick(&types, FormFactor::Phone).as_deref(), Some("t.A"));
        assert_eq!(pick(&reversed, FormFactor::Phone).as_deref(), Some("t.A"));
    }

    #[test]
    fn unparsable_models_rank_last_and_order_by_identifier() {
        let types = [device_type("t.z", "z", "iPhone", "invalid"), device_type("t.a", "a", "iPhone", "")];
        let mut reversed = types.clone();
        reversed.reverse();
        assert_eq!(pick(&types, FormFactor::Phone).as_deref(), Some("t.a"));
        assert_eq!(pick(&reversed, FormFactor::Phone).as_deref(), Some("t.a"));
        let parsed = device_type("t.parsed", "a very long name", "iPhone", "iPhone18,1");
        assert_eq!(pick(&[types[1].clone(), parsed], FormFactor::Phone).as_deref(), Some("t.parsed"));
    }

    #[test]
    fn ipods_are_never_chosen_and_the_duo_is_not_a_phone() {
        assert_eq!(pick(&[device_type("t.iPod", "iPod touch", "iPod", "iPod9,1")], FormFactor::Phone), None);
        let duo = device_type(&format!("{PREFIX}iPhone-Duo"), "iPhone Duo", "iPhone", "iPhone19,1");
        let pro = device_type("t.pro", "iPhone 18 Pro", "iPhone", "iPhone18,1");
        assert_eq!(pick(&[duo.clone(), pro], FormFactor::Phone).as_deref(), Some("t.pro"));
        assert_eq!(pick(std::slice::from_ref(&duo), FormFactor::Phone), None);
        assert_eq!(pick(std::slice::from_ref(&duo), FormFactor::Foldable).as_deref(), Some(duo.identifier.as_str()));
    }

    #[test]
    fn a_missing_or_unavailable_runtime_has_no_answer() {
        let (types, runtimes) = (captured_types(), captured_runtimes());
        assert!(newest("missing", &runtimes, &types, FormFactor::Phone).is_none());
        let off: Vec<RuntimeInfo> = runtimes.into_iter().map(|r| RuntimeInfo { available: false, ..r }).collect();
        assert!(newest(&runtime("26-5"), &off, &types, FormFactor::Phone).is_none());
    }
}
