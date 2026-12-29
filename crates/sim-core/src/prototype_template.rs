//! The template apps a prototype can be stamped from (`prototype_stamp`, #4050), which of them a spec
//! needs, and where its APK is looked for. `base` is `ondevice/android/prototype-app-shell`. `map`, in the
//! `map` directory there, is the same shell with MapLibre (#4684), so that `base` keeps its size and links no
//! HTTP client.

use std::path::{Path, PathBuf};

/// One template.
#[derive(Debug)]
pub struct Kind {
    /// What its own `capabilities.json` calls it.
    pub name: &'static str,
    /// The capabilities a spec has to come here for. What every template can do isn't repeated here: each
    /// APK lists all of its own, and stamping checks the spec against that list.
    pub capabilities: &'static [&'static str],
    /// Its APK's name, as `scripts/ondevice-build.sh android` writes it.
    pub apk: &'static str,
    pub points: Points,
}

/// The places in a template that make an app another app, besides its label, permissions and payload.
#[derive(Debug)]
pub struct Points {
    /// Its application id: `templateApplicationId` in its `stamp-points.json`, whose points all start with it.
    pub package: &'static str,
    /// The scheme its link filter has before it is stamped.
    pub scheme: &'static str,
    /// The activity's `meta-data` that tells the renderer which schemes are its own.
    pub link_schemes: &'static str,
    /// Resource names: the color behind the icon, the drawables in front of it and for a themed icon, and the
    /// splash screen's style.
    pub icon_background: &'static str,
    pub icon_foreground: &'static str,
    pub icon_monochrome: &'static str,
    pub splash_style: &'static str,
}

/// What the templates share: they are one shell, built with one manifest and one set of resources.
const SHELL: Points = Points {
    package: "dev.jasonpearson.automobile.app.template",
    scheme: "amp-template",
    link_schemes: "automobile.prototype.linkSchemes",
    icon_background: "prototype_icon_background",
    icon_foreground: "prototype_icon_foreground",
    icon_monochrome: "prototype_icon_monochrome",
    splash_style: "Theme.PrototypeApp.Splash",
};

/// Smallest first: a spec gets the first one that has what it needs.
pub const TEMPLATES: &[Kind] = &[
    Kind { name: "base", capabilities: &[], apk: "prototype-app-shell-base-debug.apk", points: SHELL },
    Kind {
        name: "map",
        capabilities: &["prototype_platform_map_v1", "prototype_platform_map_maplibre_v1"],
        apk: "prototype-app-shell-map-debug.apk",
        points: Points { package: "dev.jasonpearson.automobile.app.template.map", ..SHELL },
    },
];

/// Names a template APK to use instead of the one found beside simee.
pub const TEMPLATE_ENV: &str = "SIMEE_PROTOTYPE_TEMPLATE";

/// The template for a spec that needs the capabilities `needed`.
pub fn choose(needed: &[String]) -> Result<&'static Kind, String> {
    choose_from(TEMPLATES, needed)
}

fn choose_from(templates: &'static [Kind], needed: &[String]) -> Result<&'static Kind, String> {
    let special: Vec<&str> = needed.iter().map(String::as_str).filter(|n| templates.iter().any(|t| t.capabilities.contains(n))).collect();
    let kind = templates.iter().find(|t| special.iter().all(|n| t.capabilities.contains(n)));
    kind.ok_or_else(|| format!("no one template app has all of {}. Nothing was written", special.join(", ")))
}

/// The template an APK's `capabilities.json` calls `name`.
pub fn named(name: &str) -> Result<&'static Kind, String> {
    TEMPLATES.iter().find(|t| t.name == name).ok_or_else(|| format!("it says it is the `{name}` template, which this simee can't stamp"))
}

/// Where to look for `kind`: `explicit` alone when given (a call's `template`, or [`TEMPLATE_ENV`] in the
/// environment of the process that serves it), else `prototype-template/` beside the simee executable or
/// one directory up, then the checkout's `ondevice/out/android/`, for a simee run from `target/<profile>/`.
pub fn candidates(kind: &Kind, explicit: Option<PathBuf>, exe: Option<&Path>) -> Vec<PathBuf> {
    if let Some(path) = explicit {
        return vec![path];
    }
    let around = |exe: PathBuf| {
        let mut dirs = exe.ancestors().skip(1);
        let mut found: Vec<PathBuf> = dirs.by_ref().take(2).map(|d| d.join("prototype-template").join(kind.apk)).collect();
        found.extend(dirs.next().map(|root| root.join("ondevice/out/android").join(kind.apk)));
        found
    };
    exe.map(crate::exe::invoked_and_linked).unwrap_or_default().into_iter().flat_map(around).collect()
}

/// The error when none of them is a file.
pub fn not_built(kind: &Kind, looked: &[PathBuf]) -> String {
    let looked: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
    format!(
        "the `{}` template app, which this spec needs, isn't here: build it with `scripts/ondevice-build.sh android` (it writes ondevice/out/android/{}), \
         and pass its path as `template` or set {TEMPLATE_ENV} for the process serving the call; looked for {}",
        kind.name,
        kind.apk,
        if looked.is_empty() { "nothing (this executable's path is unknown)".to_owned() } else { looked.join(", ") }
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn needs(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn a_spec_gets_the_smallest_template_that_has_what_it_needs() {
        assert_eq!(choose(&[]).unwrap().name, "base");
        // Not a reason to take another template: `base`'s own list answers for it.
        assert_eq!(choose(&needs(&["prototype_links_v1", "prototype_unheard_of_v1"])).unwrap().name, "base");
        for map in ["prototype_platform_map_v1", "prototype_platform_map_maplibre_v1"] {
            assert_eq!(choose(&needs(&["prototype_links_v1", map])).unwrap().name, "map");
        }
        for kind in TEMPLATES {
            assert_eq!(named(kind.name).unwrap().apk, kind.apk);
        }
        assert!(named("wear").unwrap_err().contains("`wear`"));
    }

    #[test]
    fn no_two_templates_share_a_name_an_apk_or_a_package() {
        for (i, a) in TEMPLATES.iter().enumerate() {
            for b in &TEMPLATES[i + 1..] {
                assert!(a.name != b.name && a.apk != b.apk && a.points.package != b.points.package, "{} and {}", a.name, b.name);
            }
        }
    }

    #[test]
    fn needs_no_one_template_has_are_refused_together() {
        const SPLIT: &[Kind] = &[
            Kind { name: "a", capabilities: &["a"], apk: "a.apk", points: SHELL },
            Kind { name: "b", capabilities: &["b"], apk: "b.apk", points: SHELL },
        ];
        let e = choose_from(SPLIT, &needs(&["a", "b", "c"])).unwrap_err();
        assert!(e.contains("no one template") && e.contains("a, b."), "{e}");
    }

    #[test]
    fn the_template_is_the_one_given_else_beside_simee_or_in_the_checkout() {
        for kind in TEMPLATES {
            let given = Some(PathBuf::from("/x/t.apk"));
            assert_eq!(candidates(kind, given, Some(Path::new("/r/target/debug/simee"))), [PathBuf::from("/x/t.apk")]);
            let found = candidates(kind, None, Some(Path::new("/r/target/debug/simee")));
            let want = ["/r/target/debug/prototype-template", "/r/target/prototype-template", "/r/ondevice/out/android"];
            assert_eq!(found, want.map(|d| Path::new(d).join(kind.apk)));
            let e = not_built(kind, &found);
            assert!(e.contains(&format!("the `{}` template", kind.name)) && e.contains(kind.apk), "{e}");
            assert!(e.contains("ondevice-build.sh android") && not_built(kind, &[]).contains("path is unknown"));
        }
    }
}
