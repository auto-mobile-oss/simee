//! Which body a recording's device is drawn as (#6297): what its manifest says of it, which outlives the
//! device. The web player reads the same things out of the manifest and wants the same body.

use std::sync::Arc;

use sim_core::form_factor::{Density, Fold, Kind};
use sim_core::platform::Platform;

use super::{Body, all, for_profile, get};

/// What a recording says of its device.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recorded {
    /// Its id and its name.
    pub names: [String; 2],
    /// Its platform, also where the form factor isn't known.
    pub platform: Option<Platform>,
    pub kind: Option<Kind>,
    /// Pixels, and pixels per point (iOS) or per dp (Android).
    pub screen: Option<((u32, u32), f64)>,
    /// A foldable's two screens.
    pub outer: Option<(u32, u32)>,
    pub inner: Option<(u32, u32)>,
}

impl Recorded {
    /// The body it is drawn as: the one simee has for its type, found by its id or its name when the screens agree,
    /// else one made for its kind and its screen. None for a device simee has no body for.
    pub fn body(&self) -> Option<Arc<Body>> {
        // An iOS recording's id is its own, so there the name is what tells the type, unless someone changed it.
        let [id, name] = &self.names;
        let names = [id.clone(), name.clone(), name.replace(' ', "-"), name.replace(' ', "_").to_ascii_lowercase()];
        let row = |name: &String| get(name).or_else(|| all().iter().find(|b| b.name == *name).cloned());
        if let Some(known) = names.iter().filter(|n| !n.is_empty()).filter_map(row).find(|b| self.fits(b)) {
            return Some(known);
        }
        let kind = self.kind?;
        let scale = self.screen.map_or(1.0, |(_, scale)| scale).clamp(0.1, 16.0);
        let (w, h) = self.inner.or(self.screen.map(|(px, _)| px)).filter(|(w, h)| (1..=65_536).contains(w) && (1..=65_536).contains(h))?;
        let density = match kind.platform {
            Platform::Ios => Density::Scale(scale.round().max(1.0) as u32),
            Platform::Android => Density::Dpi((scale * 160.0).round() as u32),
        };
        let mut profile = kind.profile().with_screen(w, h, density);
        if let (Some(fold), Some((w, h))) = (&mut profile.fold, self.outer) {
            *fold = Fold { folded_width: w, folded_height: h, ..*fold };
        }
        for_profile(&profile)
    }

    /// Whether `b` can be this device: of its platform, with its screens.
    fn fits(&self, b: &Body) -> bool {
        let mut screens = [self.outer, self.inner, self.screen.map(|(px, _)| px)].into_iter().flatten();
        self.platform.is_none_or(|p| p == b.platform) && screens.all(|px| b.shows_scaled(px))
    }
}

#[cfg(test)]
mod tests {
    use sim_core::form_factor::FormFactor;

    use super::*;

    fn device(id: &str, name: &str, kind: Option<(Platform, FormFactor)>) -> Recorded {
        let kind = kind.map(|(p, f)| Kind::new(p, f).expect("a kind"));
        Recorded { names: [id, name].map(str::to_owned), platform: kind.map(|k| k.platform), kind, ..Recorded::default() }
    }

    fn duo(name: &str) -> Recorded {
        Recorded {
            screen: Some(((1398, 2034), 3.0)),
            outer: Some((1398, 2034)),
            inner: Some((2853, 2007)),
            ..device("00000000-0000-0000-0000-000000006295", name, Some((Platform::Ios, FormFactor::Foldable)))
        }
    }

    #[test]
    fn a_known_type_is_found_by_its_id_or_its_name() {
        let pixel = Recorded {
            screen: Some(((1080, 2092), 2.625)),
            outer: Some((1080, 2092)),
            inner: Some((2208, 1840)),
            ..device("Pixel_Fold", "Pixel Fold", Some((Platform::Android, FormFactor::Foldable)))
        };
        let phone = Recorded { platform: Some(Platform::Ios), ..device("x", "iPhone 17", None) };
        for (d, id) in [(duo("iPhone Duo"), "iPhone-Duo"), (pixel, "pixel_fold"), (phone, "iPhone-17")] {
            assert_eq!(d.body().expect("a body").id, id);
        }
    }

    /// Someone named the phone, or its AVD runs another screen than the type's: the body is made for the screen.
    #[test]
    fn an_unknown_name_and_another_screen_get_a_body_of_their_screen() {
        let b = duo("Desk phone").body().expect("a body");
        assert!(b.fold.is_some() && b.shows((2853, 2007)) && b.shows((1398, 2034)), "{b:?}");
        let odd =
            Recorded { screen: Some(((1000, 1500), 2.5)), ..device("pixel_9", "pixel_9", Some((Platform::Android, FormFactor::Phone))) };
        let b = odd.body().expect("a body");
        assert!(b.shows((1000, 1500)) && b.fold.is_none(), "{b:?}");
    }

    #[test]
    fn what_says_too_little_has_no_body() {
        assert!(Recorded::default().body().is_none());
        let phone = device("x", "Desk", Some((Platform::Ios, FormFactor::Phone)));
        assert!(phone.body().is_none(), "no screen");
        assert!(Recorded { screen: Some(((0, 9), 1.0)), ..phone }.body().is_none());
    }
}
