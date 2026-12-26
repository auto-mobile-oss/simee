//! `prototype_export` (#2533): a prototype spec as Jetpack Compose or SwiftUI source, or as AutoMobile's
//! embed envelope, with `sim_prototype`'s exporters. It runs on the host and reads no device.

use std::path::Path;

use serde_json::{Value, json};
use sim_prototype::compose_export::{ComposeOptions, export_compose};
use sim_prototype::embed_export::{NoGlyphs, export_embed};
use sim_prototype::swiftui_export::export_swiftui;

use crate::params::{need_str, opt_bool, str_param};

pub(crate) const METHODS: &[&str] = &["prototype_export"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    let spec = p.get("spec").filter(|v| !v.is_null()).ok_or("missing `spec`: a prototype spec (an object, JSON text or a file path)")?;
    let format = need_str(p, "format")?;
    let package = str_param(p, "package");
    if package.is_some() && format != "compose" {
        return Err("`package` is the Kotlin package of format compose only".into());
    }
    let path = str_param(p, "path");
    if path.is_some_and(|p| !Path::new(p).is_absolute()) {
        return Err("`path` must be absolute".into());
    }
    let overwrite = opt_bool(p, "overwrite")?.unwrap_or(false);
    // The format is checked before the spec is read.
    if !["compose", "swiftui", "embed"].contains(&format) {
        return Err(format!("`format` is compose, swiftui or embed, not `{format}`"));
    }
    let spec = crate::android_prototype::load_spec(spec, false)?;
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
        _ => {
            let e = export_embed(&spec, &NoGlyphs);
            (out["requires"], out["icons_missing"], out["warnings"]) = (json!(e.requires), json!(e.icon_missing), json!(e.warnings));
            e.text
        }
    };
    out["bytes"] = json!(source.len());
    out["sha256"] = json!(sim_core::desktop_fetch::sha256_hex(source.as_bytes()).map_err(|e| e.to_string())?);
    match path {
        Some(path) => {
            write(Path::new(path), &source, overwrite)?;
            out["path"] = json!(path);
        }
        None => out["source"] = json!(source),
    }
    Ok(out)
}

/// Writes `source` at `path`; a file there with other contents stays unless `overwrite` says so.
fn write(path: &Path, source: &str, overwrite: bool) -> Result<(), String> {
    let e = |e: std::io::Error| format!("{}: {e}", path.display());
    match std::fs::read(path) {
        Ok(old) if old == source.as_bytes() => return Ok(()),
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
        for (p, want) in [
            (json!({"format": "compose"}), "missing `spec`"),
            (json!({"spec": spec(), "format": "flutter"}), "not `flutter`"),
            (json!({"spec": spec(), "format": "swiftui", "package": "a.b"}), "compose only"),
            (json!({"spec": spec(), "format": "compose", "package": "A b"}), "invalid package"),
            (json!({"spec": spec(), "format": "compose", "path": "Home.kt"}), "must be absolute"),
            (json!({"spec": {"id": 3}, "format": "compose"}), "invalid spec at"),
        ] {
            let e = call(&p).unwrap_err();
            assert!(e.contains(want), "{p}: {e}");
        }
    }
}
