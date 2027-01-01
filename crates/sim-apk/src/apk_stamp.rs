//! A prototype's own Android app (#4050), made from a template app `ondevice/android/prototype-app-shell`
//! builds: its package, provider authorities, label, link scheme, permissions, icon and splash color
//! changed in the compiled manifest and resource table, and the spec and its files added. No Android SDK
//! tool runs. [`crate::apk_signer`] signs what this writes; `sim_prototype::stamp` decides what goes in.
//!
//! The places changed are the template's own ([`Points`]): those its `stamp-points.json` lists, its link filter
//! and its icon and splash resources. Text
//! that still holds the template's package after that is a place this doesn't know, so it is an error and
//! not an app that clashes with another on install.

use serde_json::Value as Json;

use crate::apk_zip::Archive;
use crate::app_icon::Layers;
use crate::arsc_edit::Table;
use crate::axml_edit::{self as axml, Attr, Node, Value, attr};
use sim_core::prototype_template::{self, Kind, Points};

const MANIFEST: &str = "AndroidManifest.xml";
const RESOURCES: &str = "resources.arsc";
/// Where the template looks for its spec and the spec's files (`ApkPrototypeSource`).
const PAYLOAD: &str = "assets/prototype/";
const SPLASH_BACKGROUND: &str = "windowSplashScreenBackground";
/// `android:name`.
const NAME: u32 = 0x0101_0003;
/// `android:usesPermissionFlags`, and its `neverForLocation` as the hex integer `aapt2` writes.
const USES_PERMISSION_FLAGS: u32 = 0x0101_0644;
const NEVER_FOR_LOCATION: Value = Value::Typed { kind: 0x11, data: 0x0001_0000 };
/// The largest resource table read. The template's is 574 KB.
const MAX_TABLE: usize = 32 << 20;

/// What makes one app.
#[derive(Clone, Copy, Debug)]
pub struct Stamp<'a> {
    pub package: &'a str,
    pub label: &'a str,
    pub link_scheme: &'a str,
    /// All the permissions the app asks for; the template's own go.
    pub permissions: &'a [String],
    /// `0xAARRGGBB`; the template's gray when `None`.
    pub icon_background: Option<u32>,
    pub splash: Option<u32>,
    /// The template's letter when `None`.
    pub icon: Option<&'a Layers>,
    /// `spec.json`.
    pub spec: &'a str,
    /// The spec's files, by id, and whether to pack each: a player seeks in one that isn't.
    pub assets: &'a [(&'a str, &'a [u8], bool)],
}

/// The template app, read and checked.
#[derive(Clone, Debug)]
pub struct Template<'a> {
    /// Which template it says it is.
    pub kind: &'static Kind,
    points: &'static Points,
    archive: Archive<'a>,
    manifest: Vec<Node>,
    resources: Table,
    /// What its renderer can show, from its `assets/capabilities.json`.
    pub capabilities: Vec<String>,
}

impl<'a> Template<'a> {
    /// Reads the template APK; an error says what isn't the template about it.
    pub fn read(apk: &'a [u8]) -> Result<Template<'a>, String> {
        let archive = Archive::read(apk)?;
        // Which template it is comes first: what else it must hold depends on it.
        let listed = archive.get("assets/capabilities.json", 1 << 20)?;
        let listed: Json = serde_json::from_slice(&listed).map_err(|e| format!("its capabilities.json: {e}"))?;
        let kind = prototype_template::named(listed["template"].as_str().ok_or("its capabilities.json names no template")?)?;
        let capabilities = listed["capabilities"].as_array().ok_or("its capabilities.json lists no capabilities")?;
        let capabilities = capabilities.iter().filter_map(Json::as_str).map(str::to_owned).collect();
        let points = &kind.points;
        let mut manifest = axml::read(&archive.get(MANIFEST, axml::MAX_DOCUMENT)?).map_err(|e| format!("its manifest: {e}"))?;
        let package =
            manifest.iter_mut().find_map(|n| n.start("manifest")).and_then(|a| attr(a, false, "package")?.text().map(str::to_owned));
        if package.as_deref() != Some(points.package) {
            return Err(format!("it is {}, not the template {}", package.as_deref().unwrap_or("an app with no package"), points.package));
        }
        let resources = Table::new(archive.get(RESOURCES, MAX_TABLE)?)?;
        Ok(Template { kind, points, archive, manifest, resources, capabilities })
    }

    /// The app `s` describes, not signed yet.
    pub fn stamp(&self, s: &Stamp<'_>) -> Result<Vec<u8>, String> {
        let mut out = self.archive.clone();
        out.files.retain(|f| !f.name.starts_with(PAYLOAD) && !is_signature(&f.name));
        let mut manifest = self.manifest.clone();
        stamp_manifest(&mut manifest, self.points, s)?;
        out.put(MANIFEST, axml::write(&manifest), true)?;
        let mut table = self.resources.clone();
        if let Some(argb) = s.icon_background {
            table.set_color(self.points.icon_background, argb)?;
        }
        if let Some(argb) = s.splash {
            table.set_style_color(self.points.splash_style, SPLASH_BACKGROUND, argb)?;
        }
        if let Some(icon) = s.icon {
            for (name, png) in [(self.points.icon_foreground, &icon.foreground), (self.points.icon_monochrome, &icon.monochrome)] {
                for file in table.files("drawable", name)? {
                    if !out.files.iter().any(|f| f.name == file) {
                        return Err(format!("its resources name `{file}`, which it doesn't hold"));
                    }
                    out.put(&file, png.clone(), false)?;
                }
            }
        }
        // Android 11 and later map the table from the file, so it is never packed.
        out.put(RESOURCES, table.into_bytes(), false)?;
        out.put(&format!("{PAYLOAD}spec.json"), s.spec.as_bytes().to_vec(), true)?;
        for (id, bytes, pack) in s.assets {
            out.put(&format!("{PAYLOAD}assets/{id}"), bytes.to_vec(), *pack)?;
        }
        out.write()
    }
}

/// Whether `name` is part of a JAR signature, which the stamped app's files no longer match.
fn is_signature(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.strip_prefix("META-INF/")
        .is_some_and(|f| f == "MANIFEST.MF" || f.starts_with("SIG-") || [".SF", ".RSA", ".DSA", ".EC"].iter().any(|end| f.ends_with(end)))
}

/// `text` with the template's package at its start replaced: `<template>.prototype.share` and the like.
fn repackaged(text: &str, template: &str, package: &str) -> Option<String> {
    text.strip_prefix(template).filter(|rest| rest.starts_with('.')).map(|rest| format!("{package}{rest}"))
}

fn stamp_manifest(nodes: &mut Vec<Node>, points: &Points, s: &Stamp<'_>) -> Result<(), String> {
    let missing = |what: &str| format!("its manifest has no {what}");
    // The permissions first: the template's go, whatever they are, and the app's stand where they did.
    let is_permission = |n: &Node| matches!(n, Node::Start { name, .. } | Node::End { name, .. } if name.starts_with("uses-permission"));
    let application = |n: &Node| matches!(n, Node::Start { name, .. } if &**name == "application");
    let at = nodes.iter().position(|n| is_permission(n) || application(n)).ok_or_else(|| missing("application"))?;
    nodes.retain(|n| !is_permission(n));
    let asked = s.permissions.iter().flat_map(|p| {
        let mut attrs = vec![Attr::android("name", NAME, p)];
        // A prototype's scan never says where the device is. Without this, Android 12 and later
        // would give it no results unless the app held the location permission too.
        if p == "android.permission.BLUETOOTH_SCAN" {
            let mut flags = Attr::android("usesPermissionFlags", USES_PERMISSION_FLAGS, "");
            (flags.raw, flags.value) = (None, NEVER_FOR_LOCATION);
            attrs.push(flags);
        }
        let name: std::rc::Rc<str> = "uses-permission".into();
        [Node::Start { line: 0, namespace: None, name: name.clone(), attrs }, Node::End { line: 0, namespace: None, name }]
    });
    nodes.splice(at..at, asked.collect::<Vec<_>>());

    let (mut label, mut schemes, mut filters, mut providers) = (false, false, false, false);
    for node in nodes.iter_mut() {
        if let Some(a) = node.start("manifest").and_then(|a| attr(a, false, "package")) {
            a.set_text(s.package);
        } else if let Some(a) = node.start("application").and_then(|a| attr(a, true, "label")) {
            a.set_text(s.label);
            label = true;
        } else if let Some(a) = node.start("provider").and_then(|a| attr(a, true, "authorities")) {
            let old = a.text().ok_or("a provider's authorities aren't text")?;
            let new: Vec<String> =
                old.split(';').map(|one| repackaged(one, points.package, s.package).unwrap_or_else(|| one.to_owned())).collect();
            a.set_text(&new.join(";"));
            providers = true;
        } else if let Some(attrs) = node.start("meta-data") {
            if attr(attrs, true, "name").is_some_and(|a| a.text() == Some(points.link_schemes)) {
                attr(attrs, true, "value").ok_or_else(|| missing("link schemes"))?.set_text(s.link_scheme);
                schemes = true;
            }
        } else if let Some(a) = node.start("data").and_then(|a| attr(a, true, "scheme"))
            && a.text() == Some(points.scheme)
        {
            a.set_text(s.link_scheme);
            filters = true;
        }
    }
    for (found, what) in [(label, "label"), (schemes, points.link_schemes), (filters, "filter for its links"), (providers, "providers")] {
        if !found {
            return Err(missing(what));
        }
    }
    for node in nodes.iter() {
        let Node::Start { name, attrs, .. } = node else { continue };
        if let Some(a) = attrs.iter().find(|a| a.text().is_some_and(|t| t.contains(points.package))) {
            return Err(format!("its manifest still names {} in <{name}>'s {}, a place simee doesn't stamp", points.package, a.name));
        }
    }
    Ok(())
}

/// A small template for tests, here and in the crates that stamp one.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    /// The shell's own resources and manifest with no code, signed by `apksigner`
    /// (`testdata/apk-stamp/build.sh`).
    pub const TEMPLATE: &[u8] = include_bytes!("../testdata/apk-stamp/template.apk");

    /// One of its files.
    pub fn template_file(name: &str) -> Vec<u8> {
        crate::apk_zip::Archive::read(TEMPLATE).and_then(|a| a.get(name, 1 << 20)).unwrap_or_else(|e| panic!("the fixture: {e}"))
    }

    /// The fixture as the `map` template: that one's name, package and map capabilities.
    pub fn map_template() -> Vec<u8> {
        use crate::axml_edit::{self as axml, attr};
        let edit = || -> Result<Vec<u8>, String> {
            let kind = sim_core::prototype_template::named("map")?;
            let mut apk = crate::apk_zip::Archive::read(TEMPLATE)?;
            let mut listed: serde_json::Value =
                serde_json::from_slice(&template_file("assets/capabilities.json")).map_err(|e| e.to_string())?;
            listed["template"] = kind.name.into();
            if let Some(all) = listed["capabilities"].as_array_mut() {
                all.extend(kind.capabilities.iter().map(|c| (*c).into()));
            }
            apk.put("assets/capabilities.json", listed.to_string().into_bytes(), true)?;
            let base = sim_core::prototype_template::named("base")?.points.package;
            let mut manifest = axml::read(&template_manifest())?;
            for node in &mut manifest {
                for (element, android, name) in [("manifest", false, "package"), ("provider", true, "authorities")] {
                    if let Some(a) = node.start(element).and_then(|a| attr(a, android, name)) {
                        let text = a.text().unwrap_or_default().replace(base, kind.points.package);
                        a.set_text(&text);
                    }
                }
            }
            apk.put("AndroidManifest.xml", axml::write(&manifest), true)?;
            apk.write()
        };
        edit().unwrap_or_else(|e| panic!("the map fixture: {e}"))
    }

    pub fn template_manifest() -> Vec<u8> {
        template_file("AndroidManifest.xml")
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testing::*;
    use super::*;
    use crate::axml_edit::{describe, read, write};

    const PNG: &[u8] = b"a drawing";

    fn points() -> &'static Points {
        &prototype_template::named("base").unwrap().points
    }

    fn stamp<'a>(permissions: &'a [String], icon: Option<&'a Layers>) -> Stamp<'a> {
        Stamp {
            package: "dev.jasonpearson.automobile.app.news_reader_9486cbbc",
            label: "News Reader",
            link_scheme: "amp-news-reader",
            permissions,
            icon_background: Some(0xff11_2233),
            splash: Some(0xff44_5566),
            icon,
            spec: r#"{"id":"news-reader"}"#,
            assets: &[("logo.png", PNG, true)],
        }
    }

    fn manifest(apk: &[u8]) -> String {
        describe(&read(&Archive::read(apk).unwrap().get(MANIFEST, 1 << 20).unwrap()).unwrap())
    }

    /// `SIMEE_BLESS=1` rewrites the file, to review.
    #[test]
    fn the_stamped_manifest_is_the_golden_one() {
        let permissions = ["android.permission.INTERNET".to_owned(), "android.permission.CAMERA".to_owned()];
        let out = Template::read(TEMPLATE).unwrap().stamp(&stamp(&permissions, None)).unwrap();
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/apk-stamp/stamped-manifest.txt");
        if std::env::var_os("SIMEE_BLESS").is_some() {
            std::fs::write(path, manifest(&out)).unwrap();
        }
        assert_eq!(manifest(&out), include_str!("../testdata/apk-stamp/stamped-manifest.txt"));
    }

    #[test]
    fn a_scan_permission_says_it_never_locates() {
        let permissions = ["android.permission.BLUETOOTH_CONNECT".to_owned(), "android.permission.BLUETOOTH_SCAN".to_owned()];
        let out = Template::read(TEMPLATE).unwrap().stamp(&stamp(&permissions, None)).unwrap();
        let out = manifest(&out);
        let asked: Vec<&str> = out.lines().map(str::trim).filter(|l| l.starts_with("uses-permission")).collect();
        assert_eq!(
            asked,
            [
                "uses-permission android:name=\"android.permission.BLUETOOTH_CONNECT\"",
                "uses-permission android:name=\"android.permission.BLUETOOTH_SCAN\" android:usesPermissionFlags=0x10000",
            ]
        );
    }

    #[test]
    fn the_places_stamp_points_json_lists_are_the_apps_own() {
        let out = Template::read(TEMPLATE).unwrap().stamp(&stamp(&[], None)).unwrap();
        let out = manifest(&out);
        let listed: Json = serde_json::from_str(include_str!("../testdata/apk-stamp/stamp-points.json")).unwrap();
        assert_eq!(listed["templateApplicationId"], points().package);
        for point in listed["points"].as_array().unwrap() {
            let path = point["path"].as_str().unwrap();
            // `manifest@package`, or a provider picked by its name.
            let element = path.split("android:name='").nth(1).map_or("manifest", |rest| rest.split('\'').next().unwrap());
            let line = out.lines().find(|l| if element == "manifest" { l.starts_with("manifest") } else { l.contains(element) }).unwrap();
            assert!(line.contains("=\"dev.jasonpearson.automobile.app.news_reader_9486cbbc"), "{path}: {line}");
        }
        assert!(!out.contains(points().package) && !out.contains(points().scheme) && !out.contains("uses-permission"));
    }

    #[test]
    fn the_icon_colors_spec_and_files_are_in_the_app() {
        let layers = Layers { foreground: b"front".to_vec(), monochrome: b"mono".to_vec() };
        let template = Template::read(TEMPLATE).unwrap();
        assert_eq!(template.kind.name, "base");
        assert!(template.capabilities.iter().any(|c| c == "prototype_links_v1"));
        let out = template.stamp(&stamp(&[], Some(&layers))).unwrap();
        let a = Archive::read(&out).unwrap();
        let get = |name: &str| a.get(name, 1 << 20).unwrap();
        assert_eq!(get("res/drawable-nodpi-v4/prototype_icon_foreground.png"), b"front");
        assert_eq!(get("res/drawable-nodpi-v4/prototype_icon_monochrome.png"), b"mono");
        assert_eq!(
            (get("assets/prototype/spec.json").as_slice(), get("assets/prototype/assets/logo.png").as_slice()),
            (&br#"{"id":"news-reader"}"#[..], PNG)
        );
        assert_eq!(Table::new(get(RESOURCES)).unwrap().colors(points().icon_background).unwrap(), [0xff11_2233]);
        // The code is untouched, and the same input gives the same bytes.
        assert_eq!(get("classes.dex"), template_file("classes.dex"));
        assert_eq!(template.stamp(&stamp(&[], Some(&layers))).unwrap(), out);
        // An app stamped before is stamped afresh: nothing of the first is left. (Its package isn't the template's.)
        assert!(Template::read(&out).unwrap_err().contains("not the template"));
    }

    #[test]
    fn stamping_keeps_the_license_texts() {
        let mut a = Archive::read(TEMPLATE).unwrap();
        a.put("assets/licenses.txt", b"Apache-2.0".to_vec(), true).unwrap();
        let out = Template::read(&a.write().unwrap()).unwrap().stamp(&stamp(&[], None)).unwrap();
        assert_eq!(Archive::read(&out).unwrap().get("assets/licenses.txt", 1 << 20).unwrap(), b"Apache-2.0");
    }

    /// The template with its manifest changed by `edit`.
    fn changed(edit: impl Fn(&mut Vec<Node>)) -> Vec<u8> {
        let mut a = Archive::read(TEMPLATE).unwrap();
        let mut nodes = read(&template_manifest()).unwrap();
        edit(&mut nodes);
        a.put(MANIFEST, write(&nodes), true).unwrap();
        a.write().unwrap()
    }

    #[test]
    fn a_template_simee_cannot_stamp_whole_is_refused() {
        let refused = |apk: &[u8]| Template::read(apk).and_then(|t| t.stamp(&stamp(&[], None))).unwrap_err();
        let e = refused(&changed(|n| {
            let action = n.iter_mut().find_map(|n| n.start("action")).unwrap();
            attr(action, true, "name").unwrap().set_text("dev.jasonpearson.automobile.app.template.OPEN");
        }));
        assert!(e.contains("<action>'s name"), "{e}");
        let e = refused(&changed(|n| n.retain(|n| !matches!(n, Node::Start { name, .. } | Node::End { name, .. } if &**name == "data"))));
        assert!(e.contains("filter for its links"), "{e}");
        let without = |name: &str| {
            let mut a = Archive::read(TEMPLATE).unwrap();
            a.files.retain(|f| f.name != name);
            a.write().unwrap()
        };
        for name in [MANIFEST, RESOURCES, "assets/capabilities.json"] {
            assert!(refused(&without(name)).contains(name), "{name}");
        }
        // One that says it is a template simee can't stamp, whatever it holds.
        let mut other = Archive::read(TEMPLATE).unwrap();
        other.put("assets/capabilities.json", br#"{"template": "wear", "capabilities": []}"#.to_vec(), true).unwrap();
        assert!(refused(&other.write().unwrap()).contains("the `wear` template"));
        // One that says it is another template than its package does.
        other.put("assets/capabilities.json", br#"{"template": "map", "capabilities": []}"#.to_vec(), true).unwrap();
        assert!(refused(&other.write().unwrap()).contains("not the template dev.jasonpearson.automobile.app.template.map"));
        assert!(refused(b"PK").contains("isn't a ZIP"));
    }

    #[test]
    fn the_map_template_is_stamped_at_its_own_places() {
        let apk = map_template();
        let template = Template::read(&apk).unwrap();
        assert_eq!(template.kind.name, "map");
        let out = manifest(&template.stamp(&stamp(&[], None)).unwrap());
        assert!(out.contains("dev.jasonpearson.automobile.app.news_reader_9486cbbc.androidx-startup"), "{out}");
        assert!(!out.contains("automobile.app.template") && !out.contains("amp-template"), "{out}");
    }

    #[test]
    fn a_jar_signature_is_left_out() {
        let files =
            [("META-INF/CERT.SF", true), ("META-INF/MANIFEST.MF", true), ("META-INF/a.rsa", true), ("META-INF/services/x.Y", false)];
        for (name, signature) in files {
            assert_eq!(is_signature(name), signature, "{name}");
        }
    }
}
