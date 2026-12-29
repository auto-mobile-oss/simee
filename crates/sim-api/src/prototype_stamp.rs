//! `prototype_stamp` (#4050): a prototype spec as an app of its own. This half is Android's: a signed APK for `install`,
//! made on the host from a template app with no Android SDK, JDK or Gradle. `sim_prototype::stamp`
//! decides what the app is, `sim_core::apk_stamp` writes it and `apk_signer` signs it with simee's own
//! key (`emu_avd::app_key`).

use std::path::{Path, PathBuf};
use std::time::Instant;

use emu_avd::app_key::AppKey;
use serde_json::{Value, json};
use sim_core::apk_signer::{self, Signer};
use sim_core::apk_stamp::{Stamp, Template};
use sim_core::apk_zip::MAX_APK;
use sim_core::app_icon::{self, Image, Layers};
use sim_core::desktop_fetch::sha256_hex;
use sim_core::prototype_template::{self, Kind};
use sim_core::spans::span;
use sim_prototype::stamp::{self as plan, Options};

use crate::params::{need_str, opt_bool, str_param};

#[path = "prototype_stamp_ios.rs"]
pub(crate) mod ios;

pub(crate) const METHODS: &[&str] = &["prototype_stamp"];

/// The template's own icon and splash color (`prototype_icon_background`).
const TEMPLATE_BACKGROUND: u32 = 0xfff5_f5f5;

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

pub(crate) fn call(p: &Value) -> Result<Value, String> {
    match str_param(p, "platform") {
        None | Some("android") => {}
        Some("ios") => return ios::stamp(p, &ios::codesign),
        Some(other) => return Err(format!("`platform` is android or ios, not `{other}`")),
    }
    stamp(p, &|| {
        let dir = crate::state_dir().ok_or("simee has no state directory to keep the apps' key in; set SIMEE_STATE_DIR")?;
        AppKey::load_or_create(&dir.join("prototype-apps"))
    })
}

/// The template APK's path and bytes: `kind`'s, unless the call or the environment names another.
fn template(p: &Value, kind: &Kind) -> Result<(PathBuf, Vec<u8>), String> {
    let given = str_param(p, "template").map(PathBuf::from);
    if given.as_deref().is_some_and(|t| !t.is_absolute()) {
        return Err("`template` must be absolute".into());
    }
    let explicit = given.or_else(|| std::env::var_os(prototype_template::TEMPLATE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from));
    let (path, looked) = newest(kind, explicit);
    let path = path.ok_or_else(|| prototype_template::not_built(kind, &looked))?;
    let bytes = read(&path)?;
    Ok((path, bytes))
}

/// The newest of `kind`'s templates, and where it was looked for.
fn newest(kind: &Kind, explicit: Option<PathBuf>) -> (Option<PathBuf>, Vec<PathBuf>) {
    let looked = prototype_template::candidates(kind, explicit, std::env::current_exe().ok().as_deref());
    let found: Vec<_> = looked
        .iter()
        .filter_map(|c| std::fs::metadata(c).ok().filter(std::fs::Metadata::is_file).map(|m| (c, m)))
        .map(|(c, m)| (c.clone(), m.modified().unwrap_or(std::time::UNIX_EPOCH)))
        .collect();
    (sim_core::prototype_agent::newest(&found).map(ToOwned::to_owned), looked)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let size = std::fs::metadata(path).map_err(failed)?.len();
    if size > MAX_APK as u64 {
        return Err(format!("{} is {size} bytes; a template is at most {MAX_APK}", path.display()));
    }
    std::fs::read(path).map_err(failed)
}

/// The templates apps are stamped from when a call names none.
#[cfg(unix)]
pub(crate) fn templates() -> Vec<PathBuf> {
    let set = std::env::var_os(prototype_template::TEMPLATE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    prototype_template::TEMPLATES.iter().filter_map(|kind| newest(kind, set.clone()).0).collect()
}

/// `spec` as an app of the template at `path`, not signed: for a run of simee's own on host ART, not for a device.
#[cfg(unix)]
pub(crate) fn unsigned(spec: &str, path: &Path) -> Result<Vec<u8>, String> {
    let not_one = |e: String| format!("{} can't be stamped: {e}", path.display());
    let spec: Value = serde_json::from_str(spec).map_err(|e| e.to_string())?;
    let apk = read(path)?;
    let template = Template::read(&apk).map_err(not_one)?;
    let app = plan::plan(&spec, &template.capabilities, Options { label: None, icon_background: None })?;
    let stamp = Stamp {
        package: &app.package,
        label: &app.label,
        link_scheme: &app.link_scheme,
        permissions: &app.permissions,
        icon_background: None,
        splash: None,
        icon: None,
        spec: &spec.to_string(),
        assets: &[],
    };
    template.stamp(&stamp).map_err(not_one)
}

/// Refuses a spec that needs the template `wanted` when `path`, which the call or the environment named, is another.
fn check_kind(path: &Path, given: &Template<'_>, wanted: &Kind, needs: &[String]) -> Result<(), String> {
    let lacks: Vec<&str> = needs
        .iter()
        .map(String::as_str)
        .filter(|n| wanted.capabilities.contains(n) && !given.capabilities.iter().any(|c| c == n))
        .collect();
    if lacks.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{} is the `{}` template, which can't show this spec: it lacks {}. The `{}` template ({}) has it: pass that one's path, or leave \
         `template` and {} out. Nothing was written",
        path.display(),
        given.kind.name,
        lacks.join(", "),
        wanted.name,
        wanted.apk,
        prototype_template::TEMPLATE_ENV
    ))
}

/// The icon's layers and what they were drawn from: the asset `icon`, else the label's first letter,
/// else the template's own.
fn icon(
    id: Option<&str>,
    files: &[(String, &'static str, Vec<u8>)],
    label: &str,
    background: u32,
) -> Result<(Option<Layers>, &'static str), String> {
    let letter = app_icon::letter(label);
    let Some(id) = id else {
        let layers = letter.map(|c| app_icon::monogram(c, background)).transpose()?.flatten();
        let from = if layers.is_some() { "monogram" } else { "template" };
        return Ok((layers, from));
    };
    let (_, mime, bytes) =
        files.iter().find(|(i, ..)| i == id).ok_or_else(|| format!("`icon` is the id of one of `assets`, which has no `{id}`"))?;
    let image = match *mime {
        "image/png" => app_icon::read_png(bytes)?,
        "image/jpeg" => {
            let (width, height, mut rgba) =
                sim_camera::synth::decode_jpeg(bytes).map_err(|e| format!("the icon isn't a JPEG that reads: {e}"))?;
            rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
            Image { width: width as usize, height: height as usize, rgba }
        }
        other => return Err(format!("the icon `{id}` is {other}: an app's icon is made from a PNG or a JPEG")),
    };
    Ok((Some(app_icon::from_image(&image, letter)?), "asset"))
}

fn stamp(p: &Value, key: &dyn Fn() -> Result<AppKey, String>) -> Result<Value, String> {
    let started = Instant::now();
    let spec = p.get("spec").filter(|v| !v.is_null()).ok_or("missing `spec`: a prototype spec (an object, JSON text or a file path)")?;
    let path = need_str(p, "path")?;
    if !Path::new(path).is_absolute() {
        return Err("`path` must be absolute".into());
    }
    let overwrite = opt_bool(p, "overwrite")?.unwrap_or(false);
    // The app shows it in an activity, so it has the larger budget (`AppShellLoader`).
    let spec = span("validate.contract", || crate::prototype::load_spec(spec, true))?;
    let files = span("validate.assets", || crate::prototype::app_files(p.get("assets")))?;
    let given: Vec<(&str, &str)> = files.iter().map(|(id, mime, _)| (id.as_str(), *mime)).collect();
    // Before any file is looked for: a spec no template can show is refused for that.
    let (assets_missing, needs, wanted) = span("validate.capabilities", || {
        let missing = plan::check_assets(&spec, &given)?;
        let needs = plan::needs(&spec);
        let wanted = prototype_template::choose(&needs)?;
        Ok::<_, String>((missing, needs, wanted))
    })?;
    let (template_path, apk) = span("stamp.read_template", || template(p, wanted))?;
    if Path::new(path) == template_path {
        return Err("`path` is the template itself".into());
    }
    let not_one = |e: String| format!("{} can't be stamped: {e}", template_path.display());
    let template = span("stamp.open_template", || Template::read(&apk)).map_err(not_one)?;
    check_kind(&template_path, &template, wanted, &needs)?;
    let options = Options { label: str_param(p, "label"), icon_background: str_param(p, "icon_background") };
    let app = span("validate.plan", || plan::plan(&spec, &template.capabilities, options))?;
    // An icon and a splash screen have nothing behind them for a color to let through.
    let opaque = |c: Option<u32>| c.map(app_icon::over_white);
    let (background, splash) = (opaque(app.icon_background), opaque(app.splash));
    let (layers, icon) = span("stamp.icon", || icon(str_param(p, "icon"), &files, &app.label, background.unwrap_or(TEMPLATE_BACKGROUND)))?;
    let playable = |mime: &str| mime.starts_with("video/") || mime.starts_with("audio/");
    let assets: Vec<(&str, &[u8], bool)> = files.iter().map(|(id, mime, bytes)| (id.as_str(), bytes.as_slice(), !playable(mime))).collect();
    let text = spec.to_string();
    let stamp = Stamp {
        package: &app.package,
        label: &app.label,
        link_scheme: &app.link_scheme,
        permissions: &app.permissions,
        icon_background: background,
        splash,
        icon: layers.as_ref(),
        spec: &text,
        assets: &assets,
    };
    let unsigned = span("stamp.write_app", || template.stamp(&stamp)).map_err(not_one)?;
    let key = span("stamp.key", key)?;
    let sign = |digest: &apk_signer::Hash| key.sign(digest);
    let signer = Signer { certificate: &key.certificate, public_key: &key.public_key, sign: &sign };
    let signed = span("stamp.sign", || apk_signer::sign(&unsigned, &signer))?;
    span("stamp.write_file", || crate::prototype_export::write(Path::new(path), &signed, overwrite))?;

    let sha256 = |bytes: &[u8]| sha256_hex(bytes).map_err(|e| e.to_string());
    let hex = |c: Option<u32>| format!("#{:06X}", c.unwrap_or(TEMPLATE_BACKGROUND) & 0xff_ffff);
    let (signer, template_sha256, signed_sha256) =
        span("stamp.hashes", || Ok::<_, String>((sha256(&key.certificate)?, sha256(&apk)?, sha256(&signed)?)))?;
    Ok(json!({
        "id": spec["id"],
        "platform": "android",
        "package": app.package,
        "label": app.label,
        "link_scheme": app.link_scheme,
        "permissions": app.permissions,
        "icon": icon,
        "icon_background": hex(background),
        "splash_background": hex(splash),
        "assets": given.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "assets_missing": assets_missing,
        "signer": signer,
        "template": {"name": template.kind.name, "path": template_path, "sha256": template_sha256},
        "path": path,
        "bytes": signed.len(),
        "sha256": signed_sha256,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
}

#[cfg(test)]
#[path = "prototype_stamp_tests.rs"]
mod tests;
