//! The toolbar's Link control for Android XR glasses and their phone (#1451), like an iPhone's
//! CarPlay button: on a pair of glasses, **Link phone** (a picker of the running Android phones);
//! on an Android phone while glasses run, **Link glasses**; once linked, **Unlink**, with the pair
//! and the link's state in its tooltip. It goes through the API's `link`, `unlink` and `links`
//! (#427; `sim_core::link`'s `bt-netsim` mechanism, #1455), never a desktop-only path. When linking
//! can't happen (no partner runs, or the API refused) the control is still shown, dimmed, and says
//! why: the API's own refusal text.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::{FormFactor, is_glasses_tag};
use sim_core::platform::Platform;

use crate::{Action, State, icons};

/// What a device is to the Link control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Glasses,
    Phone,
}

impl Side {
    fn partner(self) -> &'static str {
        match self {
            Side::Glasses => "phone",
            Side::Phone => "glasses",
        }
    }
}

/// A pair of Android XR glasses (an `ai-glasses` image), or an Android phone; else `None`.
pub fn side(d: &DeviceInfo) -> Option<Side> {
    if d.platform != Platform::Android {
        return None;
    }
    let tag = d.runtime_id.split(';').nth(2).unwrap_or("");
    match d.form_factor {
        Some(FormFactor::Vision) if is_glasses_tag(tag) => Some(Side::Glasses),
        Some(FormFactor::Phone) | None if !is_glasses_tag(tag) => Some(Side::Phone),
        _ => None,
    }
}

/// A link the API reported for a device.
#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    pub id: String,
    /// The other member's UDID (AVD name) and name.
    pub peer: String,
    pub peer_name: String,
    /// `active`, `pending` or `broken`, with the API's reason.
    pub state: String,
    pub reason: String,
    /// What a person still has to do (the phone's Glasses app), when the API says.
    pub needs: Option<String>,
}

impl Known {
    /// The link in `l` (a `link` result's or a `links` entry) as `device` sees it.
    pub fn from_json(l: &Value, device: &str) -> Option<Known> {
        let peer = l["members"].as_array()?.iter().find(|m| !m["device"].as_str().is_some_and(|d| d.eq_ignore_ascii_case(device)))?;
        Some(Known {
            id: l["id"].as_str()?.to_string(),
            peer: peer["device"].as_str()?.to_string(),
            peer_name: peer["name"].as_str().or(peer["device"].as_str())?.to_string(),
            state: l["state"].as_str().unwrap_or("pending").to_string(),
            reason: l["reason"].as_str().unwrap_or("").to_string(),
            needs: l["needs"].as_str().map(str::to_string),
        })
    }
}

/// What came back from the API, for the UI thread to apply ([`poll`]).
enum Landed {
    /// `links {device}`: the device's glasses link, if any.
    Links(String, Result<Option<Known>, String>),
    /// `link`: the link, or the API's refusal.
    Linked(String, Result<Known, String>),
    /// `unlink`.
    Unlinked(String, Result<(), String>),
}

/// The Link control's state for every device the window has asked about.
#[derive(Default)]
pub struct Links {
    /// Each device's glasses link, by UDID (AVD name); absent: not asked yet or none.
    pub known: HashMap<String, Known>,
    /// Devices with a `link` or `unlink` call running.
    pub busy: Vec<String>,
    /// The API's last refusal for a device's `link`, shown until something changes.
    pub refused: HashMap<String, String>,
    /// The device whose phone picker is open.
    pub picker: Option<String>,
    /// The device whose links were last asked for, so a selection asks once.
    pub asked: Option<String>,
    inbox: Arc<Mutex<Vec<Landed>>>,
}

/// What the control shows for a device.
#[derive(Clone, Debug, PartialEq)]
pub enum View {
    /// Not linked: the running partners to link with (UDID, name).
    Unlinked(Side, Vec<(String, String)>),
    /// A `link` or `unlink` is running.
    Linking(Side),
    Linked(Side, Known),
    /// Linking isn't possible now, and why.
    Unavailable(Side, String),
}

/// The control's view for `d`, given the window's devices: `None` when it has no Link control
/// (not glasses or an Android phone; a phone while no glasses run and it has no link).
pub fn view(d: &DeviceInfo, devices: &[DeviceInfo], links: &Links) -> Option<View> {
    let side = side(d)?;
    if d.state != DeviceState::Booted {
        return None;
    }
    if links.busy.iter().any(|b| b == &d.udid) {
        return Some(View::Linking(side));
    }
    if let Some(k) = links.known.get(&d.udid) {
        return Some(View::Linked(side, k.clone()));
    }
    let partners: Vec<(String, String)> = devices
        .iter()
        .filter(|o| o.udid != d.udid && o.state == DeviceState::Booted)
        .filter(|o| side_of_partner(o) == Some(side))
        .map(|o| (o.udid.clone(), crate::list::display_name(o)))
        .collect();
    if let Some(why) = links.refused.get(&d.udid) {
        return Some(View::Unavailable(side, why.clone()));
    }
    match side {
        // A phone offers glasses only while some run.
        Side::Phone if partners.is_empty() => None,
        Side::Glasses if partners.is_empty() => {
            Some(View::Unavailable(side, "No Android phone is running: boot one to link these glasses with it".into()))
        }
        _ => Some(View::Unlinked(side, partners)),
    }
}

/// `o` as a partner: the side it pairs with.
fn side_of_partner(o: &DeviceInfo) -> Option<Side> {
    side(o).map(|s| match s {
        Side::Glasses => Side::Phone,
        Side::Phone => Side::Glasses,
    })
}

/// The toolbar button for `v`: its key, label, tooltip (the reason it's dimmed, when it is) and
/// what a press does.
pub struct Button {
    pub label: String,
    pub why: Option<String>,
    pub action: Option<Action>,
}

pub const KEY: &str = "link-button";

pub fn button(device: &str, v: &View) -> Button {
    let link_label = |s: Side| format!("Link {}", s.partner());
    match v {
        View::Unlinked(side, partners) => {
            let action = match partners.as_slice() {
                [(peer, _)] => Action::Link(Op::With(device.into(), peer.clone())),
                _ => Action::Link(Op::Picker(device.into())),
            };
            let names: Vec<&str> = partners.iter().map(|(_, n)| n.as_str()).collect();
            Button { label: format!("{} ({})", link_label(*side), names.join(", ")), why: None, action: Some(action) }
        }
        View::Linking(side) => Button { label: format!("Linking {}…", side.partner()), why: Some("Linking…".into()), action: None },
        View::Linked(side, k) => {
            let mut label = format!("Unlink {} {} ({}: {})", side.partner(), k.peer_name, k.state, k.reason);
            if let Some(n) = &k.needs {
                label.push_str(&format!("; {n}"));
            }
            Button { label, why: None, action: Some(Action::Link(Op::Unlink(device.into(), k.id.clone()))) }
        }
        View::Unavailable(side, why) => Button { label: link_label(*side), why: Some(why.clone()), action: None },
    }
}

/// What the Link control does.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Open (or close) the picker of partners on the device.
    Picker(String),
    /// Link the device with the partner.
    With(String, String),
    Unlink(String, String),
}

/// Runs `op`: a call on a thread of its own (the method table in a live window); headless scenes
/// and tests apply it to the state directly.
pub fn perform(s: &mut State, op: Op) {
    match op {
        Op::Picker(device) => {
            s.links.picker = if s.links.picker.as_deref() == Some(device.as_str()) { None } else { Some(device) };
        }
        Op::With(device, peer) => {
            s.links.picker = None;
            s.links.refused.remove(&device);
            s.links.busy.push(device.clone());
            let p = json!({"devices": [device, peer]});
            spawn(s, move |call| {
                let r = call("link", &p)
                    .and_then(|v| Known::from_json(&v["link"], &device).ok_or_else(|| "the API's link has no partner".into()));
                Landed::Linked(device, r)
            });
        }
        Op::Unlink(device, id) => {
            s.links.busy.push(device.clone());
            let p = json!({"link": id});
            spawn(s, move |call| Landed::Unlinked(device, call("unlink", &p).map(|_| ())));
        }
    }
}

/// Asks the API for `device`'s glasses link once per selection.
pub fn ask(s: &mut State, device: &str) {
    if s.links.asked.as_deref() == Some(device) {
        return;
    }
    s.links.asked = Some(device.to_string());
    let device = device.to_string();
    let p = json!({"device": device});
    spawn(s, move |call| {
        let r = call("links", &p).map(|v| {
            v.as_array().into_iter().flatten().filter(|l| l["mechanism"] == "bt-netsim").find_map(|l| Known::from_json(l, &device))
        });
        Landed::Links(device, r)
    });
}

fn spawn(s: &mut State, job: impl FnOnce(&dyn Fn(&str, &Value) -> Result<Value, String>) -> Landed + Send + 'static) {
    if s.offline {
        return;
    }
    let (call, inbox, waker) = (s.api, s.links.inbox.clone(), s.waker.clone());
    std::thread::spawn(move || {
        let landed = job(&|method, p| call(&mut sim_api::Session::default(), method, p));
        inbox.lock().unwrap_or_else(|e| e.into_inner()).push(landed);
        if let Some(w) = waker {
            w();
        }
    });
}

/// Applies what the API answered; whether anything changed.
pub fn poll(s: &mut State) -> bool {
    let landed = std::mem::take(&mut *s.links.inbox.lock().unwrap_or_else(|e| e.into_inner()));
    let changed = !landed.is_empty();
    for l in landed {
        apply(&mut s.links, l);
    }
    if let Some(d) = s.selected.clone()
        && s.selected_info().is_some_and(|i| side(i).is_some() && i.state == DeviceState::Booted)
    {
        ask(s, &d);
    }
    changed
}

fn apply(links: &mut Links, l: Landed) {
    let done = |links: &mut Links, d: &str| links.busy.retain(|b| b != d);
    match l {
        Landed::Links(d, Ok(Some(k))) => {
            links.known.insert(d, k);
        }
        Landed::Links(d, _) => {
            links.known.remove(&d);
        }
        Landed::Linked(d, Ok(k)) => {
            done(links, &d);
            // The partner sees the same link from its side.
            let back = Known { peer: d.clone(), peer_name: d.clone(), ..k.clone() };
            links.known.insert(k.peer.clone(), back);
            links.known.insert(d, k);
        }
        Landed::Linked(d, Err(why)) => {
            done(links, &d);
            links.refused.insert(d, why);
        }
        Landed::Unlinked(d, r) => {
            done(links, &d);
            if let Some(k) = links.known.remove(&d) {
                links.known.remove(&k.peer);
            }
            if let Err(why) = r {
                links.refused.insert(d, why);
            }
        }
    }
}

/// The picker under the Link button while it's open: one row per running partner.
pub fn picker(s: &State, t: rune::tok::Theme) -> Option<rune::El> {
    use rune::tok::radius;
    use rune::{Color, col, row, text};
    let device = s.links.picker.as_deref()?;
    let d = s.devices.iter().find(|d| d.udid == device)?;
    let Some(View::Unlinked(side, partners)) = view(d, &s.devices, &s.links) else { return None };
    let mut menu = col()
        .key("link-picker")
        .role("menu")
        .label(format!("Link {}", side.partner()))
        .anchored(KEY, rune::Side::Bottom, rune::Align::End, 4.0)
        .modal(true, |s: &mut State| s.links.picker = None)
        .min_w(200.0)
        .padding(4.0)
        .gap(2.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45));
    for (udid, name) in partners {
        let op = Op::With(device.to_string(), udid.clone());
        menu = menu.child(
            row()
                .key(format!("link-picker:{udid}"))
                .role("menuitem")
                .label(name.clone())
                .px(10.0)
                .h(28.0)
                .center_y()
                .radius(radius::SM)
                .child(text(name).color(t.text))
                .on_press(move |s: &mut State| s.actions.push(Action::Link(op.clone()))),
        );
    }
    Some(menu)
}

/// The icon the control uses.
pub fn icon(v: &View) -> &'static rune::Icon {
    match v {
        View::Linked(..) => &icons::UNLINK,
        _ => &icons::LINK,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(udid: &str, image: &str, form_factor: FormFactor, state: DeviceState) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: udid.into(),
            state,
            runtime_id: format!("system-images;{image};arm64-v8a"),
            device_type_id: "custom".into(),
            available: true,
            platform: Platform::Android,
            form_factor: Some(form_factor),
            sub_platform: None,
            runner: None,
            physical: false,
        }
    }

    fn glasses() -> DeviceInfo {
        dev("glasses", "android-36;ai-glasses", FormFactor::Vision, DeviceState::Booted)
    }
    fn phone(udid: &str, state: DeviceState) -> DeviceInfo {
        dev(udid, "android-37.0;google_apis", FormFactor::Phone, state)
    }

    #[test]
    fn glasses_and_phones_are_told_apart_and_headsets_have_no_control() {
        assert_eq!(side(&glasses()), Some(Side::Glasses));
        assert_eq!(side(&phone("p", DeviceState::Booted)), Some(Side::Phone));
        assert_eq!(side(&dev("xr", "android-34;google-xr", FormFactor::Vision, DeviceState::Booted)), None);
        assert_eq!(side(&dev("w", "android-36;android-wear", FormFactor::Watch, DeviceState::Booted)), None);
    }

    #[test]
    fn unlinked_glasses_offer_the_running_phones() {
        let links = Links::default();
        let devices = [glasses(), phone("p1", DeviceState::Booted), phone("p2", DeviceState::Shutdown)];
        let v = view(&devices[0], &devices, &links).expect("glasses have the control");
        assert_eq!(v, View::Unlinked(Side::Glasses, vec![("p1".into(), "p1".into())]));
        let b = button("glasses", &v);
        assert_eq!(b.action, Some(Action::Link(Op::With("glasses".into(), "p1".into()))), "one phone: a press links");
        assert!(b.label.starts_with("Link phone"), "{}", b.label);
        // Two phones: a press opens the picker.
        let devices = [glasses(), phone("p1", DeviceState::Booted), phone("p2", DeviceState::Booted)];
        let v = view(&devices[0], &devices, &links).expect("test");
        assert_eq!(button("glasses", &v).action, Some(Action::Link(Op::Picker("glasses".into()))));
    }

    #[test]
    fn a_phone_offers_glasses_only_while_some_run() {
        let links = Links::default();
        let devices = [phone("p1", DeviceState::Booted)];
        assert_eq!(view(&devices[0], &devices, &links), None);
        let devices = [phone("p1", DeviceState::Booted), glasses()];
        let v = view(&devices[0], &devices, &links).expect("test");
        assert!(button("p1", &v).label.starts_with("Link glasses"));
    }

    #[test]
    fn with_no_partner_or_a_refusal_the_control_shows_why() {
        let mut links = Links::default();
        let devices = [glasses()];
        let v = view(&devices[0], &devices, &links).expect("test");
        let b = button("glasses", &v);
        assert!(b.why.as_deref().expect("test").starts_with("No Android phone is running"));
        assert_eq!(b.action, None);
        // The API's refusal text, as it gave it.
        let devices = [glasses(), phone("p1", DeviceState::Booted)];
        apply(&mut links, Landed::Linked("glasses".into(), Err("a refusal from the API".into())));
        let b = button("glasses", &view(&devices[0], &devices, &links).expect("test"));
        assert_eq!(b.why.as_deref(), Some("a refusal from the API"));
    }

    #[test]
    fn linking_then_linked_then_unlinked() {
        let mut links = Links::default();
        let devices = [glasses(), phone("p1", DeviceState::Booted)];
        links.busy.push("glasses".into());
        assert_eq!(view(&devices[0], &devices, &links), Some(View::Linking(Side::Glasses)));
        let api = json!({"link": {"id": "lnk-0000abcd", "state": "pending", "reason": "p1 runs without the link's Bluetooth", "needs": null,
            "members": [{"device": "p1", "name": "Pixel"}, {"device": "glasses", "name": "glasses"}]}});
        let k = Known::from_json(&api["link"], "glasses").expect("test");
        apply(&mut links, Landed::Linked("glasses".into(), Ok(k)));
        let v = view(&devices[0], &devices, &links).expect("test");
        let b = button("glasses", &v);
        assert!(b.label.starts_with("Unlink phone Pixel (pending: p1 runs without"), "{}", b.label);
        assert_eq!(b.action, Some(Action::Link(Op::Unlink("glasses".into(), "lnk-0000abcd".into()))));
        // The phone shows the same link from its side.
        assert!(matches!(view(&devices[1], &devices, &links), Some(View::Linked(Side::Phone, _))));
        apply(&mut links, Landed::Unlinked("glasses".into(), Ok(())));
        assert!(matches!(view(&devices[0], &devices, &links), Some(View::Unlinked(..))));
        assert!(links.known.is_empty());
    }
}
