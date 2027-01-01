//! What `manufacturer_profile` composes (#2484): for each phone maker, the keyboard an app sees typing
//! (`sim_guest::ctrlproxy`'s profiles), what its battery manager does to an app ([`crate::kill_profile`]) and
//! the display's cutout and navigation bar ([`crate::display_profile::PERSONAS`]), each with how well it is
//! known. AutoMobile's catalog (`OemPersonas.ts`): it imitates what an app observes, not the firmware.

use serde_json::{Value, json};

use crate::display_profile::{self, Persona};
use crate::kill_profile::{self, Evidence};

/// What no stock device can show; a test that needs one belongs on the maker's hardware.
pub const NOT_EMULATED: &[(&str, &str)] = &[
    ("samsung-dex", "Samsung DeX desktop mode"),
    ("knox", "Samsung Knox attestation, containers and enterprise APIs"),
    ("flip-cover-screen", "the Galaxy Z Flip's cover screen and its launcher"),
    ("spen-air-actions", "S Pen Air actions and the S Pen remote"),
    ("oem-systemui", "the maker's own SystemUI (status bar, quick settings, recents): an overlay can't replace code"),
    ("oem-unused-app-triggers", "the maker's own trigger, such as days without use, that puts an app to sleep"),
    ("firmware-update-exemption-reset", "battery exemptions a firmware update resets"),
    ("xiaomi-proprietary-appops", "Xiaomi's own app ops 10008 and 10021 (autostart, background start)"),
];

const UI: &[&str] = &["oem-systemui"];
const SAMSUNG: &[&str] = &["samsung-dex", "knox", "flip-cover-screen", "spen-air-actions", "oem-systemui", "oem-unused-app-triggers"];
const XIAOMI: &[&str] = &["xiaomi-proprietary-appops", "oem-systemui", "firmware-update-exemption-reset"];

#[derive(Clone, Copy, Debug)]
pub struct Manufacturer {
    pub oem: &'static str,
    /// The input method's typing profile.
    pub keyboard: &'static str,
    pub kill: Option<&'static str>,
    pub not_emulated: &'static [&'static str],
}

const fn oem(oem: &'static str, kill: &'static str, not_emulated: &'static [&'static str]) -> Manufacturer {
    Manufacturer { oem, keyboard: "gboard", kill: Some(kill), not_emulated }
}

pub const ALL: [Manufacturer; 13] = [
    Manufacturer { oem: "pixel-baseline", keyboard: "gboard", kill: None, not_emulated: &[] },
    Manufacturer { oem: "samsung-oneui", keyboard: "samsung", kill: Some("samsung-sleeping"), not_emulated: SAMSUNG },
    oem("xiaomi-hyperos", "xiaomi-autostart-off", XIAOMI),
    oem("oneplus-oxygenos", "oneplus-deep-optimization", UI),
    oem("oppo-coloros", "recents-swipe-force-stop", UI),
    oem("motorola", "motorola-adaptive", &[]),
    oem("huawei-emui", "huawei-powergenie", UI),
    oem("vivo-funtouch", "vivo-autostart", UI),
    oem("realme-ui", "realme-power-saver", UI),
    oem("meizu-flyme", "meizu-flyme-background", UI),
    oem("asus-zenui", "asus-power-master", UI),
    oem("sony-xperia", "sony-stamina", UI),
    oem("tecno-hios", "tecno-app-halt", UI),
];

pub fn find(id: &str) -> Result<Manufacturer, String> {
    display_profile::find_persona(id)?;
    ALL.iter().find(|m| m.oem == id).copied().ok_or_else(|| format!("no manufacturer profile `{id}`"))
}

/// Whether applying `id` ends the app's processes.
pub fn ends_app(id: &str) -> bool {
    find(id).ok().and_then(|m| m.kill).is_some_and(|k| kill_profile::profile(k).is_ok_and(|p| p.ends_app()))
}

impl Manufacturer {
    fn persona(&self) -> Result<Persona, String> {
        display_profile::find_persona(self.oem)
    }

    /// Whether it changes the display.
    pub fn display(&self) -> bool {
        self.persona().is_ok_and(|p| p.cutout.is_some() || p.nav_mode.is_some())
    }

    /// What it sets and leaves out, each with its evidence.
    pub fn describe(&self) -> Result<Value, String> {
        let persona = self.persona()?;
        let evidence = if self.keyboard == "samsung" { "experimental" } else { "focused_trace" };
        let mut facets = vec![json!({"facet": "keyboard", "profile": self.keyboard, "evidence": evidence})];
        if let Some(id) = self.kill {
            let kill = kill_profile::profile(id)?;
            facets.push(
                json!({"facet": "kill", "profile": id, "evidence": kill.evidence.as_str(), "gaps": kill.gaps, "source": kill.source}),
            );
        }
        if self.display() {
            facets.push(json!({"facet": "display", "cutout": persona.cutout, "nav_mode": persona.nav_mode,
                "evidence": Evidence::Inferred.as_str()}));
        }
        let left_out = |id: &str| NOT_EMULATED.iter().find(|(n, _)| *n == id).map(|(id, note)| json!({"id": id, "note": note}));
        let not_emulated: Vec<Value> = self.not_emulated.iter().filter_map(|id| left_out(id)).collect();
        Ok(json!({"oem": self.oem, "name": persona.name, "facets": facets, "not_emulated": not_emulated}))
    }

    /// Refuses a call that needs what this profile can't show.
    pub fn check_requires(&self, requires: &[String]) -> Result<(), String> {
        for need in requires {
            let Some((_, note)) = NOT_EMULATED.iter().find(|(id, _)| id == need) else {
                let ids: Vec<&str> = NOT_EMULATED.iter().map(|(id, _)| *id).collect();
                return Err(format!("`requires` takes {}, not `{need}`", ids.join(", ")));
            };
            if self.not_emulated.contains(&need.as_str()) {
                return Err(format!("`{need}` needs the maker's own hardware ({note}); nothing was changed"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn every_maker_names_facets_that_exist() {
        assert_eq!(ALL.map(|m| m.oem), display_profile::PERSONAS.map(|p| p.id));
        for m in ALL {
            let d = m.describe().unwrap();
            let facets = 1 + usize::from(m.kill.is_some()) + usize::from(m.display());
            assert_eq!(d["facets"].as_array().unwrap().len(), facets, "{d}");
            assert_eq!(d["not_emulated"].as_array().unwrap().len(), m.not_emulated.len(), "{d}");
        }
        assert!(ends_app("oppo-coloros") && !ends_app("pixel-baseline"));
    }

    #[test]
    fn a_need_the_maker_alone_meets_is_refused() {
        let samsung = find("samsung-oneui").unwrap();
        assert!(samsung.check_requires(&["knox".into()]).unwrap_err().contains("the maker's own hardware"));
        assert!(find("motorola").unwrap().check_requires(&["knox".into()]).is_ok());
        assert!(samsung.check_requires(&["dex".into()]).unwrap_err().contains("not `dex`"));
        assert!(find("nokia").unwrap_err().contains("must be one of pixel-baseline"));
    }
}
