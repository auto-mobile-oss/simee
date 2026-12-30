//! `prototype_stamp {platform: ios}` (#4052): a prototype spec as an iOS simulator app of its own, made
//! from the viewer `scripts/ondevice-build.sh ios:prototype-viewer` builds. The app is the viewer's
//! executable with its own `Info.plist`, icon, entitlements and saved prototype, signed ad hoc by
//! `codesign`, which is part of macOS. A simulator needs no other signature, and a phone refuses it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::app_icon;
use sim_core::desktop_fetch::sha256_hex;
use sim_core::prototype_agent::{self as agent, VIEWER_ENV, VIEWER_EXECUTABLE};
use sim_prototype::stamp::{self as plan, IosApp, Options};

use crate::params::{need_str, opt_bool, str_param};
use crate::prefs::plist::{self, Plist};

type File = (String, &'static str, Vec<u8>);

/// The bundle id in the template's entitlements, which each app's own takes the place of.
const TEMPLATE_ID: &str = "dev.jasonpearson.automobile.prototype-viewer";
const BACKGROUND: u32 = 0xff2e_59bf;
/// The icon files the viewer's `Info.plist` names, by the end of their name, and their pixels: an iPhone's, then an iPad's.
const ICONS: [(&str, usize); 4] = [("60x60@2x", 120), ("60x60@3x", 180), ("76x76@2x~ipad", 152), ("83.5x83.5@2x~ipad", 167)];
/// The spec's folder in the app, in the layout the viewer keeps a saved prototype in (`PrototypeSavedLayout`).
const SAVED: &str = "prototype";

pub(super) fn stamp(p: &Value, sign: &dyn Fn(&Path) -> Result<(), String>) -> Result<Value, String> {
    let started = Instant::now();
    let spec = p.get("spec").filter(|v| !v.is_null()).ok_or("missing `spec`: a prototype spec (an object, JSON text or a file path)")?;
    let path = Path::new(need_str(p, "path")?);
    if !path.is_absolute() || path.extension().is_none_or(|e| e != "app") {
        return Err("`path` must be absolute and end in .app".into());
    }
    let overwrite = opt_bool(p, "overwrite")?.unwrap_or(false);
    let spec = crate::prototype::load_spec(spec, false)?;
    let files = crate::prototype::app_files(p.get("assets"))?;
    if let Some((id, mime, _)) = files.iter().find(|(_, mime, _)| folder(mime).is_none()) {
        return Err(format!("asset `{id}` is {mime}: an iOS app opens images, fonts, MP4, M4A, MP3 and WebVTT captions of its own only"));
    }
    let given: Vec<(&str, &str)> = files.iter().map(|(id, mime, _)| (id.as_str(), *mime)).collect();
    let assets_missing = plan::check_assets(&spec, &given)?;
    let options = Options { label: str_param(p, "label"), icon_background: str_param(p, "icon_background") };
    let app = plan::plan_ios(&spec, options)?;
    let template = template(p)?;
    if path == template {
        return Err("`path` is the template itself".into());
    }
    let background = app.icon_background.map_or(BACKGROUND, app_icon::over_white);
    let (layers, icon) = super::icon(str_param(p, "icon"), &files, &app.label, background)?;

    refuse_other(path, overwrite)?;
    // Made whole beside `path` and then moved there.
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let making = path.with_file_name(format!(".{name}.{}", std::process::id()));
    let made = make(&making, &template, &app, &spec, &files)
        .and_then(|()| {
            for (name, side) in ICONS {
                if let Some(layers) = &layers {
                    write(&making.join(format!("PrototypeViewerIcon{name}.png")), &app_icon::flat(layers, background, side)?)?;
                }
            }
            sign(&making)
        })
        .and_then(|()| {
            if path.exists() {
                std::fs::remove_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            std::fs::rename(&making, path).map_err(|e| format!("{}: {e}", path.display()))
        });
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&making);
    }
    made?;
    let bytes = |path: PathBuf| std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()));
    let template_sha256 = sha256_hex(&mut bytes(template.join(VIEWER_EXECUTABLE))?.as_slice()).map_err(|e| e.to_string())?;
    Ok(json!({
        "id": spec["id"],
        "platform": "ios",
        "bundle_id": app.bundle_id,
        "label": app.label,
        "link_scheme": app.link_scheme,
        "permissions": app.usage.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        "icon": icon,
        "icon_background": format!("#{:06X}", background & 0xff_ffff),
        "assets": given.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "assets_missing": assets_missing,
        "template": {"name": "viewer", "path": template, "sha256": template_sha256},
        "path": path,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
}

/// Signs `app` ad hoc.
pub(super) fn codesign(app: &Path) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("an iOS app is signed with macOS's codesign: stamp it on a Mac. Nothing was written".into());
    }
    let mut cmd = Command::new("/usr/bin/codesign");
    cmd.args(["--force", "--sign", "-", "--timestamp=none"]).arg(app);
    match crate::bounded::passes(cmd, Duration::from_secs(60)) {
        Some(true) => Ok(()),
        _ => Err(format!("codesign didn't sign {}", app.display())),
    }
}

fn template(p: &Value) -> Result<PathBuf, String> {
    let given = str_param(p, "template").map(PathBuf::from);
    if given.as_deref().is_some_and(|t| !t.is_absolute()) {
        return Err("`template` must be absolute".into());
    }
    let explicit = given.or_else(|| std::env::var_os(VIEWER_ENV).filter(|v| !v.is_empty()).map(PathBuf::from));
    let looked = agent::viewer_candidates(explicit, std::env::current_exe().ok().as_deref());
    let built = |app: &PathBuf| std::fs::metadata(app.join(VIEWER_EXECUTABLE)).ok().filter(std::fs::Metadata::is_file)?.modified().ok();
    let found: Vec<_> = looked.iter().filter_map(|app| Some((app.clone(), built(app)?))).collect();
    agent::newest(&found).map(Path::to_owned).ok_or_else(|| {
        let looked: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
        format!(
            "the iOS viewer isn't built: run `scripts/ondevice-build.sh ios:prototype-viewer` (macOS with Xcode; it writes \
             ondevice/out/ios/prototype-viewer/{}), and pass its path as `template` or set {VIEWER_ENV} for the process serving the call; looked for {}",
            agent::VIEWER_APP,
            looked.join(", ")
        )
    })
}

/// Only another app of the viewer's is replaced, and only when asked.
fn refuse_other(path: &Path, overwrite: bool) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    if !path.is_dir() || path.is_symlink() || !path.join(VIEWER_EXECUTABLE).is_file() {
        return Err(format!("{} exists and isn't a prototype's app; it is left as it is", path.display()));
    }
    if !overwrite {
        return Err(format!("{} exists; pass overwrite: true to replace it", path.display()));
    }
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn make(app: &Path, template: &Path, plan: &IosApp, spec: &Value, files: &[File]) -> Result<(), String> {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir(app).map_err(|e| failed(app, e))?;
    for entry in std::fs::read_dir(template).map_err(|e| failed(template, e))? {
        let from = entry.map_err(|e| failed(template, e))?.path();
        // Everything of the template's is a file but its signature.
        if let Some(name) = from.file_name().filter(|_| from.is_file()) {
            std::fs::copy(&from, app.join(name)).map_err(|e| failed(&from, e))?;
        }
    }
    let not_one = |e: String| format!("{} can't be stamped: {e}", template.display());
    let (info, executable) = (app.join("Info.plist"), app.join(VIEWER_EXECUTABLE));
    let read = |path: &Path| std::fs::read(path).map_err(|e| failed(path, e));
    let plist = info_plist(read_info(&read(&info)?).map_err(not_one)?, plan).map_err(not_one)?;
    write(&info, &plist::encode(&plist)?)?;

    let mut program = read(&executable)?;
    let entitlements = sim_core::codesign::read(&program).and_then(|s| s.entitlements_xml).unwrap_or_default();
    if !entitlements.contains(TEMPLATE_ID) {
        return Err(not_one(format!("its entitlements don't name {TEMPLATE_ID}")));
    }
    let own = entitlements.replace(TEMPLATE_ID, &plan.bundle_id);
    sim_core::codesign::replace_entitlements(&mut program, &own).map_err(not_one)?;
    write(&executable, &program)?;

    let saved = app.join(SAVED);
    let mut lists = json!({"assets": [], "fonts": [], "media": []});
    std::fs::create_dir(&saved).map_err(|e| failed(&saved, e))?;
    for (id, mime, bytes) in files {
        let (list, ext) = folder(mime).ok_or("an asset the viewer can't open")?;
        let sha256 = sha256_hex(&mut bytes.as_slice()).map_err(|e| e.to_string())?;
        let file = format!("{list}/{sha256}.{ext}");
        std::fs::create_dir_all(saved.join(list)).map_err(|e| failed(&saved, e))?;
        write(&saved.join(&file), bytes)?;
        if let Some(list) = lists[list].as_array_mut() {
            list.push(json!({"id": id, "file": file, "sha256": sha256, "mediaType": mime}));
        }
    }
    // The version with media has at least one such file (`PrototypeSavedLayoutReader`).
    let has_media = lists["media"].as_array().is_some_and(|m| !m.is_empty());
    let mut manifest = json!({"formatVersion": 1, "specFile": "spec.json", "assets": lists["assets"], "fonts": lists["fonts"]});
    if has_media {
        manifest["formatVersion"] = 2.into();
        manifest["media"] = lists["media"].take();
    }
    write(&saved.join("manifest.json"), manifest.to_string().as_bytes())?;
    write(&saved.join("spec.json"), spec.to_string().as_bytes())
}

/// The list and folder of a file in the saved layout, and its extension there. The layout also has WebM and Ogg,
/// which AVFoundation can't open.
fn folder(mime: &str) -> Option<(&'static str, &'static str)> {
    Some(match mime {
        "image/png" => ("assets", "png"),
        "image/jpeg" => ("assets", "jpg"),
        "image/webp" => ("assets", "webp"),
        "font/ttf" => ("fonts", "ttf"),
        "font/otf" => ("fonts", "otf"),
        "video/mp4" => ("media", "mp4"),
        "audio/mp4" => ("media", "m4a"),
        "audio/mpeg" => ("media", "mp3"),
        "text/vtt" => ("media", "vtt"),
        _ => return None,
    })
}

/// An app's `Info.plist`, binary or XML: Xcode writes the one, and a build that copies its source has the other.
pub(crate) fn read_info(bytes: &[u8]) -> Result<Plist, String> {
    fn plist(v: Value) -> Result<Plist, String> {
        Ok(match v {
            Value::Bool(b) => Plist::Bool(b),
            Value::Number(n) => match n.as_i64() {
                Some(n) => Plist::Integer(n.into()),
                None => Plist::Real(n.as_f64().ok_or("a number out of range")?),
            },
            Value::String(s) => Plist::String(s),
            Value::Array(items) => Plist::Array(items.into_iter().map(plist).collect::<Result<_, _>>()?),
            Value::Object(entries) => Plist::Dict(entries.into_iter().map(|(k, v)| Ok((k, plist(v)?))).collect::<Result<_, String>>()?),
            Value::Null => return Err("a null".into()),
        })
    }
    if bytes.starts_with(b"bplist") {
        return plist::decode(bytes);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "its Info.plist isn't a property list")?;
    plist(sim_core::plist::xml_to_json(text).ok_or("its Info.plist isn't a property list")?)
}

/// The template's `Info.plist` as `app`'s: its id, name and link scheme, and only its own usage descriptions.
fn info_plist(template: Plist, app: &IosApp) -> Result<Plist, String> {
    let Plist::Dict(mut entries) = template else { return Err("its Info.plist isn't a dictionary".into()) };
    if entries.iter().find(|(k, _)| k == "CFBundleExecutable").and_then(|(_, v)| v.as_str()) != Some(VIEWER_EXECUTABLE) {
        return Err(format!("its Info.plist doesn't name {VIEWER_EXECUTABLE}"));
    }
    let text = |s: &str| Plist::String(s.to_owned());
    let urls = Plist::Dict(vec![
        ("CFBundleURLName".into(), text(&app.bundle_id)),
        ("CFBundleURLSchemes".into(), Plist::Array(vec![text(&app.link_scheme)])),
    ]);
    let mut own = vec![
        ("CFBundleIdentifier".to_owned(), text(&app.bundle_id)),
        ("CFBundleName".into(), text(&app.label)),
        ("CFBundleDisplayName".into(), text(&app.label)),
        ("CFBundleURLTypes".into(), Plist::Array(vec![urls])),
    ];
    if app.plays_in_background {
        own.push(("UIBackgroundModes".into(), Plist::Array(vec![text("audio")])));
    }
    own.extend(app.usage.iter().map(|(key, purpose)| (key.clone(), text(purpose))));
    entries.retain(|(k, _)| !(k.starts_with("NS") && k.ends_with("UsageDescription")) && !own.iter().any(|(o, _)| o == k));
    entries.extend(own);
    Ok(Plist::Dict(entries))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use sim_core::codesign::testing::{macho, superblob};
    use sim_core::scratch::Scratch;

    const INFO: &str = include_str!("../../../ondevice/ios/prototype-agent/Viewer/Info.plist");
    const ENTITLEMENTS: &str = include_str!("../../../ondevice/ios/prototype-agent/Viewer/Viewer.entitlements");

    fn viewer(dir: &Path) -> PathBuf {
        let app = dir.join("PrototypeViewer.app");
        std::fs::create_dir_all(app.join("_CodeSignature")).unwrap();
        let padded = format!("{ENTITLEMENTS}{}", "\n".repeat(400));
        std::fs::write(app.join(VIEWER_EXECUTABLE), macho(&superblob(&[]), Some(&padded))).unwrap();
        std::fs::write(app.join("Info.plist"), INFO).unwrap();
        std::fs::write(app.join("PrototypeViewerIcon60x60@2x.png"), b"template").unwrap();
        app
    }

    fn call(dir: &Path, more: Value) -> Result<Value, String> {
        let spec = json!({"id": "news-reader", "window": {"placement": {"type": "fullscreen"}},
            "requires": {"platform": ["location"], "permissions": [{"name": "location", "purpose": "To show shops near you."}]},
            "root": {"type": "column", "children": [{"type": "image", "asset": "logo"}, {"type": "image", "asset": "hero"}]}});
        let mut p = json!({"platform": "ios", "spec": spec, "path": dir.join("News.app"), "template": dir.join("PrototypeViewer.app")});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        stamp(&p, &|_| Ok(()))
    }

    #[test]
    fn a_spec_becomes_an_app_with_its_own_id_name_icon_reasons_and_files() {
        let dir = Scratch::new("simee-stamp-ios");
        viewer(dir.path());
        let logo = sim_core::frame::encode_rgba(1, 1, &[9, 9, 9, 255]).unwrap();
        std::fs::write(dir.path().join("logo.png"), &logo).unwrap();
        let assets = json!([{"id": "logo", "path": dir.path().join("logo.png")}]);
        let out = call(dir.path(), json!({"assets": assets})).unwrap();
        let id = "dev.jasonpearson.automobile.app.news-reader-9486cbbc";
        assert_eq!((&out["bundle_id"], &out["label"], &out["icon"]), (&json!(id), &json!("News Reader"), &json!("monogram")));
        assert_eq!((&out["assets"], &out["assets_missing"]), (&json!(["logo"]), &json!(["hero"])));

        let app = dir.path().join("News.app");
        let info = plist::decode(&std::fs::read(app.join("Info.plist")).unwrap()).unwrap();
        let text = |k: &str| info.get(k).and_then(Plist::as_str).map(str::to_owned);
        assert_eq!((text("CFBundleIdentifier").as_deref(), text("CFBundleDisplayName").as_deref()), (Some(id), Some("News Reader")));
        assert_eq!(text("NSLocationWhenInUseUsageDescription").as_deref(), Some("To show shops near you."));
        assert_eq!((text("NSCameraUsageDescription"), text("NSFaceIDUsageDescription")), (None, None));
        assert!(format!("{:?}", info.get("CFBundleURLTypes")).contains("amp-news-reader"));
        let signed = sim_core::codesign::read(&std::fs::read(app.join(VIEWER_EXECUTABLE)).unwrap()).unwrap().entitlements_xml.unwrap();
        assert!(signed.matches(id).count() == 2 && !signed.contains(TEMPLATE_ID), "{signed}");
        let icon = app_icon::read_png(&std::fs::read(app.join("PrototypeViewerIcon60x60@3x.png")).unwrap()).unwrap();
        assert_eq!((icon.width, icon.height, &icon.rgba[..4]), (180, 180, &[0x2e, 0x59, 0xbf, 255][..]));
        // An iPad shows a blank icon unless the plist names its sizes and the files are there.
        let pad = format!("{:?}", info.get("CFBundleIcons~ipad"));
        for (name, side) in ICONS {
            let icon = app_icon::read_png(&std::fs::read(app.join(format!("PrototypeViewerIcon{name}.png"))).unwrap()).unwrap();
            assert_eq!((icon.width, icon.height), (side, side), "{name}");
            let base = format!("PrototypeViewerIcon{}", name.split('@').next().unwrap());
            assert!(pad.contains(&format!("\"{base}\"")), "{base}: {pad}");
        }

        let manifest: Value = serde_json::from_slice(&std::fs::read(app.join("prototype/manifest.json")).unwrap()).unwrap();
        let file = manifest["assets"][0]["file"].as_str().unwrap();
        assert_eq!(std::fs::read(app.join("prototype").join(file)).unwrap(), logo);
        assert_eq!((&manifest["formatVersion"], &manifest["fonts"]), (&json!(1), &json!([])));
        assert!(app.join("prototype/spec.json").is_file() && !app.join("_CodeSignature").exists());
    }

    #[test]
    fn a_video_and_its_captions_are_files_of_the_app() {
        let dir = Scratch::new("simee-stamp-ios");
        viewer(dir.path());
        let clip = b"\0\0\0\x18ftypmp42 a clip";
        std::fs::write(dir.path().join("clip.mp4"), clip).unwrap();
        std::fs::write(dir.path().join("words.vtt"), "WEBVTT\n\n00:00.000 --> 00:01.000\nHi\n").unwrap();
        std::fs::write(dir.path().join("clip.webm"), b"\x1a\x45\xdf\xa3 a clip").unwrap();
        let spec = json!({"id": "clips", "window": {"placement": {"type": "fullscreen"}},
            "requires": {"platform": ["media"]}, "media": {"players": {"main": {"kind": "video", "source": {"asset": "clip"}}}},
            "root": {"type": "videoPlayer", "player": "main", "fullscreen": true, "pictureInPicture": true, "captions": [{"id": "en", "label": "English", "language": "en", "source": {"asset": "words"}}]}});
        let file = |id: &str, name: &str| json!({"id": id, "path": dir.path().join(name)});
        let out = call(dir.path(), json!({"spec": spec, "assets": [file("clip", "clip.mp4"), file("words", "words.vtt")]})).unwrap();
        assert_eq!((&out["assets"], &out["assets_missing"]), (&json!(["clip", "words"]), &json!([])));
        let info = plist::decode(&std::fs::read(dir.path().join("News.app/Info.plist")).unwrap()).unwrap();
        assert!(format!("{:?}", info.get("UIBackgroundModes")).contains("audio"), "picture-in-picture needs it");
        let saved = dir.path().join("News.app/prototype");
        let manifest: Value = serde_json::from_slice(&std::fs::read(saved.join("manifest.json")).unwrap()).unwrap();
        assert_eq!((&manifest["formatVersion"], &manifest["assets"]), (&json!(2), &json!([])));
        let media = &manifest["media"][0];
        assert_eq!((&media["id"], &media["mediaType"]), (&json!("clip"), &json!("video/mp4")));
        assert_eq!(std::fs::read(saved.join(media["file"].as_str().unwrap())).unwrap(), clip);
        let refused = call(dir.path(), json!({"spec": spec, "overwrite": true, "assets": [file("clip", "clip.webm")]})).unwrap_err();
        assert!(refused.contains("video/webm") && refused.contains("MP4"), "{refused}");
    }

    #[test]
    fn what_is_at_the_path_stays_unless_it_is_an_app_to_replace() {
        let dir = Scratch::new("simee-stamp-ios");
        let template = viewer(dir.path());
        call(dir.path(), json!({})).unwrap();
        assert!(call(dir.path(), json!({})).unwrap_err().contains("overwrite: true"));
        call(dir.path(), json!({"overwrite": true, "label": "Other"})).unwrap();
        let other = dir.path().join("Mine.app");
        std::fs::create_dir(&other).unwrap();
        assert!(call(dir.path(), json!({"overwrite": true, "path": other})).unwrap_err().contains("isn't a prototype's app"));
        assert!(call(dir.path(), json!({"path": template, "overwrite": true})).unwrap_err().contains("template itself"));
        assert!(call(dir.path(), json!({"path": dir.path().join("x")})).unwrap_err().contains(".app"));
        // A signature that fails leaves nothing behind.
        let p = json!({"spec": {"id": "a", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": "Hi"}},
            "path": dir.path().join("A.app"), "template": template});
        assert_eq!(stamp(&p, &|_| Err("no codesign".into())).unwrap_err(), "no codesign");
        let mut left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["Mine.app", "News.app", "PrototypeViewer.app"]);
    }

    #[test]
    fn what_the_viewer_cannot_open_is_refused() {
        let dir = Scratch::new("simee-stamp-ios");
        let app = viewer(dir.path());
        let none = call(dir.path(), json!({"template": dir.path().join("none.app")})).unwrap_err();
        assert!(none.contains("ios:prototype-viewer"), "{none}");
        std::fs::write(app.join(VIEWER_EXECUTABLE), macho(&superblob(&[]), None)).unwrap();
        assert!(call(dir.path(), json!({})).unwrap_err().contains("entitlements"));
        assert!(!dir.path().join("News.app").exists());
    }
}
