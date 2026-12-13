//! The scene's devices and where they stand (#156): `scene_set`'s `devices`, `layout`, and a
//! device's `x_mm` and `z_mm`, resolved against the backends' real devices and their bodies' real
//! sizes, and the placement `scene_get` and `scene_set` answer with. The state is
//! `sim_body::scene`'s; the arithmetic is `sim_body::scene::layout`.

use serde_json::{Value, json};
use sim_body::scene::layout::{self, Item};
use sim_body::scene::{Layout, Scene};

use crate::methods::Session;
use crate::params::str_param;
use crate::scene::{Placing, num};

/// A device's body size, mm: width, height, thickness.
fn size_of(s: &mut Session, udid: &str, p: &Value) -> Result<[f32; 3], String> {
    let mut ask = json!({"device": udid});
    if let Some(platform) = p.get("platform") {
        ask["platform"] = platform.clone();
    }
    let (platform, udid) = crate::methods::resolve(s, &ask)?;
    let body = crate::finish::device_body(s, platform, &udid, p)?.ok_or_else(|| format!("no 3D body for `{udid}`"))?;
    Ok(body.size)
}

/// Where `layout` puts `members` now, the positions of `scene` the free layout keeps.
fn arranged(s: &mut Session, p: &Value, scene: &Scene, layout: Layout, members: &[String]) -> Result<Vec<layout::Placement>, String> {
    let items = members
        .iter()
        .map(|m| Ok(Item { size: size_of(s, m, p)?, at: scene.positions.get(m).copied() }))
        .collect::<Result<Vec<_>, String>>()?;
    Ok(layout::arrange(layout, &items))
}

/// What `scene_set` changes about the devices: `devices` (each resolved to its UDID, so a made-up
/// one is refused) and the position of `device` (`x_mm`, `z_mm`, the UDID `device` resolved to).
/// A position made while the layout computes them (and names no layout) first takes where every
/// member stands now, so setting one moves only that device, and the layout becomes `free`.
pub(crate) fn placing(s: &mut Session, p: &Value, device: Option<&str>) -> Result<Placing, String> {
    let mut out = Placing::default();
    if let Some(list) = p.get("devices").filter(|v| !v.is_null()) {
        let list = list.as_array().ok_or("`devices` must be a list of devices")?;
        let mut members = Vec::new();
        for q in list {
            let q = q.as_str().ok_or_else(|| format!("`devices` holds device names or ids, not {q}"))?;
            let mut one = json!({"device": q, "flip": true});
            if let Some(platform) = p.get("platform") {
                one["platform"] = platform.clone();
            }
            let udid = crate::methods::scene_device(s, &one)?.ok_or_else(|| format!("no device matches `{q}`"))?;
            members.push(udid);
        }
        out.members = Some(members);
    }
    let (x, z) = (num(p, "x_mm")?, num(p, "z_mm")?);
    if x.is_none() && z.is_none() {
        return Ok(out);
    }
    let device = device.ok_or("`x_mm` and `z_mm` are for one device: say which one with `device`")?;
    let scene = crate::scene::snapshot();
    let members = out.members.clone().unwrap_or_else(|| scene.members.clone());
    let Some(at) = members.iter().position(|m| m == device) else {
        return Err(format!("{device} isn't in the scene: list it in `devices` to place it"));
    };
    let current = arranged(s, p, &scene, scene.layout, &members)?;
    let kept = scene.layout == Layout::Free || str_param(p, "layout").is_some();
    if !kept {
        for (m, placed) in members.iter().zip(&current) {
            out.positions.insert(m.clone(), placed.position);
        }
    }
    let [cx, cz] = current[at].position;
    out.positions.insert(device.to_owned(), [x.unwrap_or(cx), z.unwrap_or(cz)]);
    Ok(out)
}

/// Adds `arranged` to a scene answer: where each member stands now, mm, and its footprint.
/// A member whose body can't be read says why instead, and the rest is still answered.
pub(crate) fn annotate(s: &mut Session, p: &Value, out: &mut Value) {
    let scene = crate::scene::snapshot();
    if scene.members.is_empty() {
        return;
    }
    let sizes: Vec<Result<[f32; 3], String>> = scene.members.iter().map(|m| size_of(s, m, p)).collect();
    if let Some(e) = sizes.iter().find_map(|r| r.as_ref().err()) {
        out["arranged_error"] = json!(e);
        return;
    }
    let items: Vec<Item> = scene
        .members
        .iter()
        .zip(&sizes)
        .map(|(m, size)| Item { size: size.clone().unwrap_or_default(), at: scene.positions.get(m).copied() })
        .collect();
    let placed = layout::arrange(scene.layout, &items);
    out["arranged"] = scene
        .members
        .iter()
        .zip(placed.iter().zip(&items))
        .map(|(m, (at, it))| {
            let round = |v: f32| (f64::from(v) * 100.0).round() / 100.0;
            json!({"device": m, "x_mm": round(at.position[0]), "z_mm": round(at.position[1]), "yaw": round(at.yaw), "size_mm": it.size})
        })
        .collect();
}
