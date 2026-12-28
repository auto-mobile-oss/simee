//! The template apps a prototype can be stamped from (`prototype_stamp`, #4050), which of them a spec
//! needs, and where its APK is looked for. `base` is `ondevice/android/prototype-app-shell`. `map` will add
//! a map renderer (#4684) so that `base` keeps its size; nothing builds it yet, so a spec with a map is
//! refused by that name and never put on `base`, which can't draw it.

use std::path::{Path, PathBuf};

/// One template.
#[derive(Debug)]
pub struct Kind {
    /// What its own `capabilities.json` calls it.
    pub name: &'static str,
    /// The capabilities a spec has to come here for. What every template can do isn't repeated here: each
    /// APK lists all of its own, and stamping checks the spec against that list.
    pub capabilities: &'static [&'static str],
    /// `None` until something builds it.
    pub app: Option<App>,
}

/// A template that exists.
#[derive(Debug)]
pub struct App {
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

/// Smallest first: a spec gets the first one that has what it needs.
pub const TEMPLATES: &[Kind] = &[
    Kind {
        name: "base",
        capabilities: &[],
        app: Some(App {
            apk: "prototype-app-shell-base-debug.apk",
            points: Points {
                package: "dev.jasonpearson.automobile.app.template",
                scheme: "amp-template",
                link_schemes: "automobile.prototype.linkSchemes",
                icon_background: "prototype_icon_background",
                icon_foreground: "prototype_icon_foreground",
                icon_monochrome: "prototype_icon_monochrome",
                splash_style: "Theme.PrototypeApp.Splash",
            },
        }),
    },
    Kind { name: "map", capabilities: &["prototype_platform_map_v1", "prototype_platform_map_maplibre_v1"], app: None },
];

/// Names a template APK to use instead of the one found beside simee.
pub const TEMPLATE_ENV: &str = "SIMEE_PROTOTYPE_TEMPLATE";

/// The template for a spec that needs the capabilities `needed`.
pub fn choose(needed: &[String]) -> Result<&'static App, String> {
    choose_from(TEMPLATES, needed)
}

fn choose_from(templates: &'static [Kind], needed: &[String]) -> Result<&'static App, String> {
    let special: Vec<&str> = needed.iter().map(String::as_str).filter(|n| templates.iter().any(|t| t.capabilities.contains(n))).collect();
    let kind = templates.iter().find(|t| special.iter().all(|n| t.capabilities.contains(n)));
    let kind = kind.ok_or_else(|| format!("no one template app has all of {}. Nothing was written", special.join(", ")))?;
    kind.app.as_ref().ok_or_else(|| {
        format!(
            "this spec needs the `{}` template app ({}), which simee doesn't have yet. Nothing was written",
            kind.name,
            special.join(", ")
        )
    })
}

/// The template an APK's `capabilities.json` calls `name`.
pub fn named(name: &str) -> Result<(&'static Kind, &'static App), String> {
    let kind = TEMPLATES.iter().find(|t| t.name == name);
    kind.and_then(|k| Some((k, k.app.as_ref()?)))
        .ok_or_else(|| format!("it says it is the `{name}` template, which this simee can't stamp"))
}

/// Where to look for `app`: `explicit` alone when given (a call's `template`, or [`TEMPLATE_ENV`] in the
/// environment of the process that serves it), else `prototype-template/` beside the simee executable or
/// one directory up, then the checkout's `ondevice/out/android/`, for a simee run from `target/<profile>/`.
pub fn candidates(app: &App, explicit: Option<PathBuf>, exe: Option<&Path>) -> Vec<PathBuf> {
    if let Some(path) = explicit {
        return vec![path];
    }
    let mut dirs = exe.into_iter().flat_map(Path::ancestors).skip(1);
    let beside: Vec<PathBuf> = dirs.by_ref().take(2).map(|d| d.join("prototype-template").join(app.apk)).collect();
    beside.into_iter().chain(dirs.next().map(|root| root.join("ondevice/out/android").join(app.apk))).collect()
}

/// The error when none of them is a file.
pub fn not_built(app: &App, looked: &[PathBuf]) -> String {
    let looked: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
    format!(
        "the template app isn't here: build it with `scripts/ondevice-build.sh android` (it writes ondevice/out/android/{}), \
         and pass its path as `template` or set {TEMPLATE_ENV} for the process serving the call; looked for {}",
        app.apk,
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
        let base = TEMPLATES[0].app.as_ref().unwrap().apk;
        assert_eq!(choose(&[]).unwrap().apk, base);
        // Not a reason to take another template: `base`'s own list answers for it.
        assert_eq!(choose(&needs(&["prototype_links_v1", "prototype_unheard_of_v1"])).unwrap().apk, base);
        for map in ["prototype_platform_map_v1", "prototype_platform_map_maplibre_v1"] {
            let e = choose(&needs(&["prototype_links_v1", map])).unwrap_err();
            assert!(
                e.contains("the `map` template") && e.contains(map) && !e.contains("links") && e.contains("Nothing was written"),
                "{e}"
            );
        }
        assert_eq!(named("base").unwrap().1.apk, base);
        for name in ["map", "wear"] {
            assert!(named(name).unwrap_err().contains(name));
        }
    }

    #[test]
    fn needs_no_one_template_has_are_refused_together() {
        const SPLIT: &[Kind] = &[Kind { name: "a", capabilities: &["a"], app: None }, Kind { name: "b", capabilities: &["b"], app: None }];
        let e = choose_from(SPLIT, &needs(&["a", "b", "c"])).unwrap_err();
        assert!(e.contains("no one template") && e.contains("a, b."), "{e}");
    }

    #[test]
    fn the_template_is_the_one_given_else_beside_simee_or_in_the_checkout() {
        let app = choose(&[]).unwrap();
        assert_eq!(candidates(app, Some("/x/t.apk".into()), Some(Path::new("/r/target/debug/simee"))), [PathBuf::from("/x/t.apk")]);
        let found = candidates(app, None, Some(Path::new("/r/target/debug/simee")));
        let want = ["/r/target/debug/prototype-template", "/r/target/prototype-template", "/r/ondevice/out/android"];
        assert_eq!(found, want.map(|d| Path::new(d).join(app.apk)));
        assert!(not_built(app, &found).contains("ondevice-build.sh android") && not_built(app, &[]).contains("path is unknown"));
    }
}
