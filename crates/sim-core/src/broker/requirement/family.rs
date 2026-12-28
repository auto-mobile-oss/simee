//! Hardware families (#5566): a line of devices across its generations, read from a device type's
//! identifier or an AVD's profile id, so a device row alone says which it is in.
//!
//! - iOS, as AutoMobile's `model-type` divides them: `iPhone` (every one that is no Pro, Pro Max,
//!   Air or Duo), `iPhone Pro`, `iPhone Pro Max`, `iPhone Air`, `iPhone Duo`, `iPad`, `iPad mini`,
//!   `iPad Air` and `iPad Pro`. An iPad whose type names its screen is in the family of that size
//!   too: `iPad Pro 13-inch`.
//! - Android: a Pixel's profile id without its generation: `pixel_9_pro` is `pixel_pro`, `pixel_9a`
//!   is `pixel_a`.

use super::Refusal;
use crate::platform::Platform;

/// The families a device type (its identifier) or AVD profile (its id) is in, the narrowest first;
/// none for one simee doesn't know.
pub fn families(platform: Platform, hardware: &str) -> Vec<String> {
    match platform {
        Platform::Ios => apple(hardware),
        Platform::Android => pixel(hardware).into_iter().collect(),
    }
}

/// The family called `name`, ignoring case, in its own spelling, when `hardware` is in it.
pub fn find_family(platform: Platform, hardware: &str, name: &str) -> Option<String> {
    families(platform, hardware).into_iter().find(|f| f.eq_ignore_ascii_case(name))
}

/// Orders one family's hardware, the newest last: an Apple product model's numbers (`iPad16,3`), a Pixel's generation.
pub(super) fn generation(platform: Platform, hardware: &str, model: &str) -> (u64, u64) {
    let number = |s: &str| s.parse().unwrap_or(0);
    match platform {
        Platform::Ios => {
            model.trim_start_matches(|c: char| c.is_ascii_alphabetic()).split_once(',').map_or((0, 0), |(a, b)| (number(a), number(b)))
        }
        Platform::Android => {
            (number(&hardware.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect::<String>()), 0)
        }
    }
}

/// The refusal for a family none of `hardware` is in, listing those they are in.
pub(super) fn unknown<'a>(platform: Platform, name: &str, hardware: impl Iterator<Item = &'a str>) -> Refusal {
    let known: std::collections::BTreeSet<String> = hardware.flat_map(|h| families(platform, h)).collect();
    let known = if known.is_empty() { "none".to_owned() } else { known.into_iter().collect::<Vec<_>>().join(", ") };
    Refusal::unsupported(
        format!("no {} device type is in a family called {name:?}; the families here: {known}", platform.label()),
        Some("hardware.family"),
    )
}

/// `com.apple.CoreSimulator.SimDeviceType.iPad-Pro-11-inch-M4-8GB` and older spellings such as
/// `iPad-Pro--12-9-inch---6th-generation-`.
fn apple(identifier: &str) -> Vec<String> {
    let tail = identifier.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    let words: Vec<&str> = tail.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    match words.split_first() {
        Some((&"iphone", rest)) => iphone(rest).map(str::to_owned).into_iter().collect(),
        Some((&"ipad", rest)) => ipad(rest),
        _ => Vec::new(),
    }
}

/// A word that starts with a number, such as `17`, `6s`, `3rd` or `8gb`: a generation or a size.
fn numbered(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_digit())
}

fn iphone(words: &[&str]) -> Option<&'static str> {
    let words: Vec<&str> = words.iter().copied().filter(|w| !numbered(w)).collect();
    match words[..] {
        ["pro"] => Some("iPhone Pro"),
        ["pro", "max"] => Some("iPhone Pro Max"),
        ["air"] => Some("iPhone Air"),
        ["duo"] => Some("iPhone Duo"),
        _ if words.iter().all(|w| matches!(*w, "plus" | "mini" | "se" | "generation" | "x" | "xr" | "xs" | "max")) => Some("iPhone"),
        _ => None,
    }
}

fn ipad(words: &[&str]) -> Vec<String> {
    let family = match words.first() {
        Some(&"pro") => "iPad Pro",
        Some(&"air") => "iPad Air",
        Some(&"mini") => "iPad mini",
        // `iPad-A16`, `iPad-10th-generation`.
        None => "iPad",
        Some(w) if numbered(w) || w.strip_prefix('a').is_some_and(numbered) => "iPad",
        Some(_) => return Vec::new(),
    };
    // `13-inch`, `12-9-inch`.
    let number = |w: &str| w.bytes().all(|b| b.is_ascii_digit());
    let size = words.iter().position(|w| *w == "inch").map(|end| {
        let start = words[..end].iter().rposition(|w| !number(w)).map_or(0, |i| i + 1);
        words[start..end].join(".")
    });
    let sized = size.filter(|s| !s.is_empty()).map(|s| format!("{family} {s}-inch"));
    sized.into_iter().chain([family.to_owned()]).collect()
}

fn pixel(id: &str) -> Option<String> {
    let id = id.to_ascii_lowercase();
    let words: Vec<&str> = id.split('_').map(|w| w.trim_start_matches(|c: char| c.is_ascii_digit())).filter(|w| !w.is_empty()).collect();
    (words.first() == Some(&"pixel")).then(|| words.join("_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_types_fall_in_the_families_automobile_has() {
        for (id, want) in [
            ("iPhone-17", vec!["iPhone"]),
            ("iPhone-16e", vec!["iPhone"]),
            ("iPhone-16-Plus", vec!["iPhone"]),
            ("iPhone-13-mini", vec!["iPhone"]),
            ("iPhone-SE-3rd-generation", vec!["iPhone"]),
            ("iPhone-Xs-Max", vec!["iPhone"]),
            ("iPhone-17-Pro", vec!["iPhone Pro"]),
            ("iPhone-17-Pro-Max", vec!["iPhone Pro Max"]),
            ("iPhone-Air", vec!["iPhone Air"]),
            ("iPhone-Duo", vec!["iPhone Duo"]),
            ("iPhone-Vista", vec![]),
            ("iPad-A16", vec!["iPad"]),
            ("iPad-10th-generation", vec!["iPad"]),
            ("iPad-mini-A17-Pro", vec!["iPad mini"]),
            ("iPad-mini-6th-generation", vec!["iPad mini"]),
            ("iPad-Air--5th-generation-", vec!["iPad Air"]),
            ("iPad-Air-13-inch-M3", vec!["iPad Air 13-inch", "iPad Air"]),
            ("iPad-Pro-11-inch-M4-8GB", vec!["iPad Pro 11-inch", "iPad Pro"]),
            ("iPad-Pro--12-9-inch---6th-generation-", vec!["iPad Pro 12.9-inch", "iPad Pro"]),
            ("Apple-Watch-Ultra-2-49mm", vec![]),
        ] {
            assert_eq!(families(Platform::Ios, &format!("com.apple.CoreSimulator.SimDeviceType.{id}")), want, "{id}");
        }
    }

    #[test]
    fn a_pixel_loses_its_generation() {
        for (id, want) in [
            ("pixel_9", "pixel"),
            ("pixel", "pixel"),
            ("pixel_9_pro_xl", "pixel_pro_xl"),
            ("pixel_9a", "pixel_a"),
            ("pixel_fold", "pixel_fold"),
        ] {
            assert_eq!(families(Platform::Android, id), [want], "{id}");
        }
        assert!(families(Platform::Android, "surface_duo").is_empty() && families(Platform::Android, "custom").is_empty());
        assert_eq!(find_family(Platform::Android, "pixel_9", "Pixel").as_deref(), Some("pixel"));
        assert_eq!(find_family(Platform::Android, "pixel_9_pro", "pixel"), None);
    }

    #[test]
    fn the_newest_of_a_family_has_the_highest_model() {
        assert!(generation(Platform::Ios, "", "iPad16,1") > generation(Platform::Ios, "", "iPad14,1"));
        assert!(generation(Platform::Ios, "", "iPad13,16") > generation(Platform::Ios, "", "iPad13,1"));
        assert!(generation(Platform::Android, "pixel_10_pro", "") > generation(Platform::Android, "pixel_9_pro", ""));
        assert_eq!(generation(Platform::Android, "pixel", ""), (0, 0));
    }
}
