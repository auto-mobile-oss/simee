//! The revisions this process keeps of the prototypes it has shown, found by the prototype's id for
//! `prototype_export {id}` (#2533). A dismissed prototype is still kept, as in AutoMobile.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use sim_core::error_detail::coded;
use sim_prototype::revisions::Platform;
use sim_prototype::web_page::image_ids;

use super::assets::Image;
use super::{DEVICES, State, lock, store_key, unkeyed};

/// One kept revision, and the images its device was sent for it.
#[derive(Debug)]
pub(crate) struct Kept {
    pub spec: Value,
    pub images: Vec<Image>,
    pub device: String,
    pub on_ios: bool,
    pub revision: u64,
    pub device_revision: Option<u64>,
    /// The kept revisions, oldest first.
    pub revisions: Vec<u64>,
}

/// Prototype `id` at `revision` (the latest without one), on `device` (a resolved id) when it was shown on
/// several. With `within` ([`crate::WITHIN`]) the other devices' prototypes count as never shown: no answer,
/// a refusal's included, says a word of them.
pub(crate) fn kept(id: &str, device: Option<&str>, revision: Option<u64>, within: Option<&Value>) -> Result<Kept, String> {
    let theirs = |udid: &str| within.is_some_and(|w| !w["devices"].as_array().is_some_and(|ids| ids.iter().any(|i| i == udid)));
    let named = |udid: &str| device.is_none_or(|d| d == udid || (sim_core::device::is_udid(d) && d.eq_ignore_ascii_case(udid)));
    let mut devices: Vec<(String, Arc<Mutex<State>>)> =
        lock(&DEVICES).iter().filter(|(udid, _)| !theirs(udid) && named(udid)).map(|(udid, state)| (udid.clone(), state.clone())).collect();
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    let mut known = BTreeSet::new();
    devices.retain(|(udid, state)| {
        let (prefix, state) = (store_key(udid, ""), lock(state));
        let ids: Vec<&str> = state.revisions.ids().into_iter().filter_map(|key| key.strip_prefix(&prefix)).collect();
        known.extend(ids.iter().map(|&id| id.to_owned()));
        ids.contains(&id)
    });
    let [(udid, state)] = devices.as_slice() else {
        let why = if devices.is_empty() {
            let known = if known.is_empty() { "none".into() } else { known.into_iter().collect::<Vec<_>>().join(", ") };
            format!("unknown prototype \"{id}\": this server hasn't shown it. Known prototypes: {known}. Show it with `prototype` first")
        } else {
            let on = devices.iter().map(|(udid, _)| udid.as_str()).collect::<Vec<_>>().join(", ");
            format!("prototype \"{id}\" was shown on several devices: name one with `device` ({on})")
        };
        return Err(coded("bad_request", why));
    };
    let (key, state) = (store_key(udid, id), lock(state));
    let refused = |e: sim_prototype::revisions::RevisionError| coded("bad_request", unkeyed(&e.to_string(), udid));
    let found = state.revisions.revision(&key, revision, None).map_err(refused)?;
    let revisions = state.revisions.history(&key, None).map_err(refused)?.iter().map(|r| r.revision).collect();
    let used = image_ids(&found.spec);
    Ok(Kept {
        spec: found.spec.clone(),
        // Only the ones it names: a page has room for few.
        images: state.images.iter().filter(|(id, ..)| used.contains(id)).cloned().collect(),
        device: udid.clone(),
        on_ios: found.platform == Some(Platform::Ios),
        revision: found.revision,
        device_revision: found.device_revision,
        revisions,
    })
}
