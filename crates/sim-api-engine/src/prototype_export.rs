//! `prototype_export` (#2533): a prototype spec as Jetpack Compose or SwiftUI source, or as AutoMobile's
//! embed envelope, with `sim_prototype`'s exporters, or as a web page to open in a browser. The spec is given, or
//! is a revision `prototype` kept when it showed one (`id`). It runs on the host and reads no device.

use std::path::Path;

use serde_json::{Value, json};
use sim_core::error_detail::coded;
use sim_prototype::compose_export::{ComposeOptions, export_compose};
use sim_prototype::embed_export::{NoGlyphs, export_embed};
use sim_prototype::swiftui_export::export_swiftui;
use sim_prototype::web_page::{PageImage, render_page};

use crate::params::{need_str, opt_bool, str_param};
use crate::prototype::{Kept, kept};
use crate::session::Session;

pub const METHODS: &[&str] = &["prototype_export"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

pub fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    call_with(crate::table::resolve, s, p)
}

/// [`call`] resolving a named `device` with `resolve`.
#[doc(hidden)]
pub(crate) fn call_with(resolve: crate::table::Resolve, s: &mut Session, p: &Value) -> Result<Value, String> {
    let bad = |why: &str| Err(coded("bad_request", why));
    let given = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
    need_str(p, "format")?;
    let Some(id) = str_param(p, "id") else {
        // A `device` isn't refused: the API clients name their session's in every call.
        if given("revision") {
            return bad("`revision` is a shown prototype's: it goes with `id`");
        }
        return export(p, None);
    };
    if given("spec") {
        return bad("give `spec` or `id`, not both");
    }
    if given("assets") {
        return bad("`assets` goes with `spec`: a shown prototype's images are the ones its device was sent");
    }
    let revision = match p.get("revision").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => match v.as_u64() {
            Some(n) if n > 0 => Some(n),
            _ => return bad("`revision` must be a positive whole number; leave it out for the latest"),
        },
    };
    let device = if given("device") { Some(resolve(s, p)?.1) } else { None };
    export(p, Some(kept(id, device.as_deref(), revision, p.get(crate::WITHIN))?))
}

/// The spec of `shown`, or else the call's own, in the call's format.
fn export(p: &Value, shown: Option<Kept>) -> Result<Value, String> {
    let format = need_str(p, "format")?;
    let given = p.get("spec").filter(|v| !v.is_null());
    let package = str_param(p, "package");
    if package.is_some() && format != "compose" {
        return Err("`package` is the Kotlin package of format compose only".into());
    }
    let path = str_param(p, "path");
    if path.is_some_and(|p| !Path::new(p).is_absolute()) {
        return Err("`path` must be absolute".into());
    }
    if format != "web"
        && let Some(name) = ["frame", "assets"].into_iter().find(|n| p.get(n).is_some_and(|v| !v.is_null()))
    {
        return Err(coded("bad_request", format!("`{name}` is for format web only")));
    }
    let overwrite = opt_bool(p, "overwrite")?.unwrap_or(false);
    // The format is checked before the spec is read.
    if !["compose", "swiftui", "embed", "web"].contains(&format) {
        return Err(coded("bad_request", format!("`format` is compose, swiftui, embed or web, not `{format}`")));
    }
    let spec = match (&shown, given) {
        (Some(shown), _) => shown.spec.clone(),
        (None, Some(spec)) => crate::prototype::load_spec(spec, false)?,
        (None, None) => {
            let why = "missing `spec`, a prototype spec (an object, JSON text or a file path), or `id`, a prototype this server has shown";
            return Err(coded("bad_request", why));
        }
    };
    let mut out = json!({"id": spec.get("id"), "format": format});
    let source = match format {
        "compose" => {
            let e = export_compose(&spec, &ComposeOptions { package: package.map(str::to_owned) }).map_err(|e| e.to_string())?;
            (out["name"], out["package"], out["warnings"]) = (json!(e.function_name), json!(e.package), json!(e.warnings));
            e.source
        }
        "swiftui" => {
            let e = export_swiftui(&spec).map_err(|e| e.to_string())?;
            (out["name"], out["warnings"]) = (json!(e.type_name), json!(e.warnings));
            e.source
        }
        "web" => {
            let files = match &shown {
                Some(shown) => shown.images.clone(),
                None => crate::prototype::images(p.get("assets"))?,
            };
            // As AutoMobile: the frame of the platform that showed it.
            let frame = str_param(p, "frame").or(shown.as_ref().filter(|s| s.on_ios).map(|_| "iphone-16"));
            let images: Vec<PageImage<'_>> = files.iter().map(|(id, mime, bytes)| PageImage { id, mime, bytes }).collect();
            let page = render_page(&spec, frame, &images).map_err(|e| coded("bad_request", e))?;
            (out["frame"], out["warnings"]) = (json!(page.frame), json!(page.warnings));
            (out["icons_missing"], out["images_missing"]) = (json!(page.icons_missing), json!(page.images_missing));
            page.html
        }
        _ => {
            let e = export_embed(&spec, &NoGlyphs);
            (out["requires"], out["icons_missing"], out["warnings"]) = (json!(e.requires), json!(e.icon_missing), json!(e.warnings));
            e.text
        }
    };
    if let Some(shown) = shown {
        (out["device"], out["revision"], out["revisions"]) = (json!(shown.device), json!(shown.revision), json!(shown.revisions));
        if let Some(revision) = shown.device_revision {
            out["device_revision"] = json!(revision);
        }
    }
    out["bytes"] = json!(source.len());
    out["sha256"] = json!(sim_core::desktop_fetch::sha256_hex(source.as_bytes()).map_err(|e| e.to_string())?);
    match path {
        Some(path) => {
            write(Path::new(path), source.as_bytes(), overwrite)?;
            out["path"] = json!(path);
        }
        None => out["source"] = json!(source),
    }
    Ok(out)
}

/// Writes `source` at `path`; a file there with other contents stays unless `overwrite` says so.
pub fn write(path: &Path, source: &[u8], overwrite: bool) -> Result<(), String> {
    let e = |e: std::io::Error| format!("{}: {e}", path.display());
    match std::fs::read(path) {
        Ok(old) if old == source => return Ok(()),
        Ok(_) if !overwrite => return Err(format!("{} exists with other contents; pass overwrite: true to replace it", path.display())),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(e(err)),
    }
    std::fs::write(path, source).map_err(e)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn call(p: &Value) -> Result<Value, String> {
        super::call(&mut Session::default(), p)
    }

    fn spec() -> Value {
        json!({"id": "home", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": "Hello"}})
    }

    #[test]
    fn each_format_gives_its_source() {
        for (format, name, has) in [("compose", json!("HomeScreen"), "@Composable"), ("swiftui", json!("HomeScreen"), "import SwiftUI")] {
            let out = call(&json!({"spec": spec(), "format": format})).unwrap();
            assert_eq!(out["name"], name, "{out}");
            let source = out["source"].as_str().unwrap();
            assert!(source.contains(has) && source.contains("Hello"), "{source}");
            assert_eq!(out["bytes"], source.len());
        }
        let out = call(&json!({"spec": spec().to_string(), "format": "embed"})).unwrap();
        let envelope: Value = serde_json::from_str(out["source"].as_str().unwrap()).unwrap();
        assert_eq!(envelope["format"], sim_prototype::embed_export::EMBED_FORMAT);
        let out = call(&json!({"spec": spec(), "format": "compose", "package": "com.example.home"})).unwrap();
        assert!(out["source"].as_str().unwrap().contains("package com.example.home"));
    }

    #[test]
    fn a_web_page_without_a_path_is_the_source() {
        // As a session's client sends it, with its own device.
        let out = call(&json!({"spec": spec(), "format": "web", "device": "d"})).unwrap();
        assert!(out["source"].as_str().unwrap().starts_with("<!doctype html>") && out.get("path").is_none());
    }

    #[test]
    fn one_shown_on_ios_is_in_an_iphone_unless_a_frame_is_named() {
        let frame = |on_ios: bool, p: Value| {
            let kept = Kept {
                spec: spec(),
                images: vec![],
                device: "d".into(),
                on_ios,
                revision: 2,
                device_revision: Some(7),
                revisions: vec![2],
            };
            let out = export(&p, Some(kept)).unwrap();
            assert_eq!((&out["device_revision"], &out["images_missing"]), (&json!(7), &json!([])));
            out["frame"].as_str().unwrap().to_owned()
        };
        assert_eq!(frame(true, json!({"format": "web"})), "iphone-16");
        assert_eq!(frame(false, json!({"format": "web"})), "pixel-9");
        assert_eq!(frame(true, json!({"format": "web", "frame": "pixel-9"})), "pixel-9");
    }

    #[test]
    fn a_web_page_is_written_with_its_images() {
        let dir = sim_core::scratch::Scratch::new("simee-export-web");
        let (path, image, font) = (dir.path().join("home.html"), dir.path().join("a.png"), dir.path().join("a.ttf"));
        std::fs::write(&image, b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x02\0\0\0\x01").unwrap();
        std::fs::write(&font, [0, 1, 0, 0]).unwrap();
        let mut spec = spec();
        spec["root"] = json!({"type": "image", "asset": "logo"});
        let p = |file: &Path| json!({"spec": spec, "format": "web", "path": path, "frame": "iphone-16", "assets": [{"id": "logo", "path": file}]});
        let out = call(&p(&image)).unwrap();
        assert_eq!((&out["frame"], &out["images_missing"], &out["path"]), (&json!("iphone-16"), &json!([]), &json!(path)), "{out}");
        let html = std::fs::read_to_string(&path).unwrap();
        assert!(html.starts_with("<!doctype html>") && html.contains("--pa-0-ar:2/1;"));
        assert_eq!(out["bytes"], html.len());
        let e = call(&p(&font)).unwrap_err();
        assert!(e.contains("`logo`") && e.contains("font/ttf"), "{e}");
    }

    #[test]
    fn a_file_is_kept_unless_told_otherwise() {
        let dir = sim_core::scratch::Scratch::new("simee-export");
        let path = dir.path().join("Home.swift");
        let p = |more: Value| {
            let mut p = json!({"spec": spec(), "format": "swiftui", "path": path});
            p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            p
        };
        let out = call(&p(json!({}))).unwrap();
        assert!(out.get("source").is_none() && out["path"] == json!(path));
        call(&p(json!({}))).unwrap();
        std::fs::write(&path, "mine").unwrap();
        assert!(call(&p(json!({}))).unwrap_err().contains("overwrite: true"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        call(&p(json!({"overwrite": true}))).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("SwiftUI"));
    }

    #[test]
    fn a_bad_call_says_what_is_wrong() {
        // `/x` has no drive, so it isn't absolute on Windows. Nothing is written: the frame is refused first.
        let absolute = std::env::temp_dir().join("home.html");
        for (p, want) in [
            (json!({"format": "compose"}), "missing `spec`"),
            (json!({"spec": spec(), "format": "flutter"}), "not `flutter`"),
            (json!({"spec": spec(), "format": "swiftui", "package": "a.b"}), "compose only"),
            (json!({"spec": spec(), "format": "compose", "package": "A b"}), "invalid package"),
            (json!({"spec": spec(), "format": "compose", "path": "Home.kt"}), "must be absolute"),
            (json!({"spec": spec(), "id": "home", "format": "web"}), "not both"),
            (json!({"spec": spec(), "revision": 1, "format": "web"}), "goes with `id`"),
            (json!({"id": "home", "assets": [], "format": "web"}), "goes with `spec`"),
            (json!({"id": "home", "revision": 0, "format": "web"}), "positive whole number"),
            (json!({"spec": spec(), "format": "web", "path": absolute, "frame": "pixel-1"}), "pixel-9"),
            (json!({"spec": spec(), "format": "embed", "frame": "pixel-9"}), "format web only"),
            (json!({"spec": {"id": 3}, "format": "compose"}), "invalid spec at"),
        ] {
            let e = call(&p).unwrap_err();
            assert!(e.contains(want), "{p}: {e}");
        }
    }
}
