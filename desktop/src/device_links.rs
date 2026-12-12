//! Linked devices as data (#3502, part of #428): the device list's groups (a phone with its watch,
//! car or headset under it, phones first), the tether pairs the stage draws, a state chip per link
//! with the record's reason, the Pair with... candidates for a selected device, and why a pair is
//! refused, before anything is tried. Pure: the links are `sim_core::link`'s `LinkView`s (the API's
//! own output) and the reasons come from the same `links` answer, by link id. `device_groups.rs`
//! (the tabs layout's own grouping) is separate from this.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

use sim_core::device::DeviceInfo;
use sim_core::link::{self, Candidate, DeviceLinks, LinkKind, LinkState, LinkView, Role};
use sim_core::platform::Platform;

/// Each link's reason by its id, as the API's `links` entries give it.
pub type Reasons = HashMap<String, String>;

/// The device links of `views`, keyed by device.
pub fn links_of(views: &[LinkView]) -> DeviceLinks {
    link::by_device(views)
}

fn key(d: &DeviceInfo) -> (Platform, String) {
    link::device_key(d.platform, &d.udid)
}

fn is_phone(d: &DeviceInfo) -> bool {
    d.form_factor == Some(sim_core::form_factor::FormFactor::Phone)
}

/// A device and what is listed under it, as indices into the device list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub lead: usize,
    /// Its linked watch, car or headset, in the order its links come.
    pub under: Vec<usize>,
}

/// The device list as groups: phones first (each with the devices linked to it as their partner),
/// then every other device in list order. A device is under at most one phone, the first whose
/// links name it; a phone listed after its partner still leads.
pub fn groups(devices: &[DeviceInfo], links: &DeviceLinks) -> Vec<Group> {
    let index: HashMap<(Platform, String), usize> = devices.iter().enumerate().map(|(i, d)| (key(d), i)).collect();
    let mut placed = vec![false; devices.len()];
    let mut out: Vec<Group> = Vec::new();
    for (i, d) in devices.iter().enumerate().filter(|(_, d)| is_phone(d)) {
        placed[i] = true;
        let mut under = Vec::new();
        for l in links.get(&key(d)).into_iter().flatten().filter(|l| l.role == Role::Phone.as_str()) {
            for peer in &l.peers {
                let Some(platform) = Platform::parse(&peer.platform) else { continue };
                let Some(&j) = index.get(&link::device_key(platform, &peer.device)) else { continue };
                if peer.role != Role::Phone.as_str() && peer.role != Role::Peer.as_str() && !placed[j] && !is_phone(&devices[j]) {
                    placed[j] = true;
                    under.push(j);
                }
            }
        }
        out.push(Group { lead: i, under });
    }
    out.extend((0..devices.len()).filter(|i| !placed[*i]).map(|lead| Group { lead, under: Vec::new() }));
    out
}

/// A pair of devices a link joins, for the stage to draw a tether between.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tether {
    pub link: String,
    pub kind: String,
    /// Indices into the device list: the phone first.
    pub from: usize,
    pub to: usize,
    pub state: &'static str,
}

/// The tethers among `devices`: one per pair-kind link whose two members are both listed. A
/// `network` link has no tether (it is any number of peers); its chips still show.
pub fn tethers(devices: &[DeviceInfo], views: &[LinkView]) -> Vec<Tether> {
    let index: HashMap<(Platform, String), usize> = devices.iter().enumerate().map(|(i, d)| (key(d), i)).collect();
    let mut out = Vec::new();
    for v in views.iter().filter(|v| v.kind != LinkKind::Network.as_str() && v.members.len() == 2) {
        let found: Vec<(usize, &str)> = v
            .members
            .iter()
            .filter_map(|m| Some((*index.get(&link::device_key(Platform::parse(&m.platform)?, &m.device))?, m.role.as_str())))
            .collect();
        let [a, b] = found[..] else { continue };
        let (from, to) = if a.1 == Role::Phone.as_str() { (a.0, b.0) } else { (b.0, a.0) };
        out.push(Tether { link: v.id.clone(), kind: v.kind.clone(), from, to, state: v.state.as_str() });
    }
    out
}

/// One link's chip on a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    pub link: String,
    pub kind: String,
    /// What this device is in the link.
    pub role: String,
    pub state: LinkState,
    /// The chip's text: the kind and the state.
    pub text: String,
    /// The record's reason; empty when it gave none.
    pub reason: String,
    /// The other members' ids.
    pub peers: Vec<String>,
}

/// The chips of `device`, one per link it is in, in the order the links come.
pub fn chips(device: &DeviceInfo, links: &DeviceLinks, reasons: &Reasons) -> Vec<Chip> {
    links
        .get(&key(device))
        .into_iter()
        .flatten()
        .filter_map(|l| {
            let state = LinkState::parse(l.state).ok()?;
            Some(Chip {
                link: l.id.clone(),
                kind: l.kind.clone(),
                role: l.role.clone(),
                state,
                text: format!("{} {}", l.kind, l.state),
                reason: reasons.get(&l.id).cloned().unwrap_or_default(),
                peers: l.peers.iter().map(|p| p.device.clone()).collect(),
            })
        })
        .collect()
}

fn candidate(d: &DeviceInfo) -> Candidate<'_> {
    Candidate { id: &d.udid, name: &d.name, platform: d.platform, form_factor: d.form_factor }
}

/// What the rules say about pairing `a` with `b` (as `kind`, or the kind their form factors
/// decide): the kind, or the refusal `link::plan` gives.
pub fn explain(a: &DeviceInfo, b: &DeviceInfo, kind: Option<LinkKind>) -> Result<LinkKind, String> {
    link::plan(kind, &[candidate(a), candidate(b)]).map(|(kind, _)| kind)
}

/// The devices `selected` can be paired with: those the rules accept as a pair (no `network`
/// kind: that is any two devices) that it isn't linked to already. In list order.
pub fn candidates<'a>(selected: &DeviceInfo, devices: &'a [DeviceInfo], links: &DeviceLinks) -> Vec<&'a DeviceInfo> {
    let mine = links.get(&key(selected));
    let linked = |d: &DeviceInfo| {
        mine.into_iter()
            .flatten()
            .flat_map(|l| &l.peers)
            .any(|p| Platform::parse(&p.platform) == Some(d.platform) && p.device.eq_ignore_ascii_case(&d.udid))
    };
    devices.iter().filter(|d| key(d) != key(selected) && !linked(d)).filter(|d| explain(selected, d, None).is_ok()).collect()
}

#[cfg(test)]
mod tests {
    use sim_core::device::DeviceState;
    use sim_core::form_factor::FormFactor;
    use sim_core::link::RecordMember;

    use super::*;

    fn dev(udid: &str, form_factor: FormFactor) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: udid.into(),
            state: DeviceState::Booted,
            runtime_id: String::new(),
            device_type_id: "custom".into(),
            available: true,
            platform: Platform::Android,
            form_factor: Some(form_factor),
            sub_platform: None,
            runner: None,
            physical: false,
        }
    }

    fn member(platform: &str, device: &str, role: &str) -> RecordMember {
        RecordMember { platform: platform.into(), device: device.into(), role: role.into() }
    }

    fn view(id: &str, kind: &str, state: LinkState, members: Vec<RecordMember>) -> LinkView {
        LinkView { id: id.into(), kind: kind.into(), mechanism: "net-forward".into(), state, members }
    }

    fn views() -> Vec<LinkView> {
        vec![
            view("l1", "watch-phone", LinkState::Active, vec![member("android", "phone", "phone"), member("android", "watch", "watch")]),
            view("l2", "car-phone", LinkState::Broken, vec![member("android", "phone", "phone"), member("android", "car", "car")]),
        ]
    }

    fn list() -> Vec<DeviceInfo> {
        vec![dev("watch", FormFactor::Watch), dev("car", FormFactor::Auto), dev("phone", FormFactor::Phone), dev("tab", FormFactor::Tablet)]
    }

    #[test]
    fn a_watch_phone_and_a_car_phone_link_group_three_devices_under_one_phone() {
        let devices = list();
        let g = groups(&devices, &links_of(&views()));
        // Phones first; the phone's watch then its car; the unlinked tablet after.
        assert_eq!(g, vec![Group { lead: 2, under: vec![0, 1] }, Group { lead: 3, under: vec![] }]);
    }

    #[test]
    fn a_device_without_links_stays_in_list_order_after_the_phones() {
        let devices = list();
        let g = groups(&devices, &DeviceLinks::new());
        assert_eq!(g.iter().map(|g| g.lead).collect::<Vec<_>>(), vec![2, 0, 1, 3]);
    }

    #[test]
    fn tethers_run_from_the_phone_to_its_partner() {
        let t = tethers(&list(), &views());
        assert_eq!((t[0].from, t[0].to, t[0].state), (2, 0, "active"));
        assert_eq!((t[1].from, t[1].to, t[1].state), (2, 1, "broken"));
        assert_eq!(t.len(), 2);
        // A partner that isn't listed has no tether.
        assert_eq!(tethers(&list()[1..], &views()).len(), 1);
    }

    #[test]
    fn a_broken_links_chip_carries_its_reason() {
        let reasons: Reasons = [("l2".to_string(), "car no longer exists".to_string())].into();
        let links = links_of(&views());
        let devices = list();
        let c = chips(&devices[2], &links, &reasons);
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].text.as_str(), c[0].reason.as_str()), ("watch-phone active", ""));
        assert_eq!((c[1].state, c[1].reason.as_str(), c[1].role.as_str()), (LinkState::Broken, "car no longer exists", "phone"));
        assert_eq!(chips(&devices[1], &links, &reasons)[0].peers, vec!["phone"]);
        assert!(chips(&devices[3], &links, &reasons).is_empty());
    }

    #[test]
    fn candidates_for_a_phone_include_an_unlinked_watch_and_exclude_a_tablet() {
        let mut devices = list();
        devices.push(dev("watch2", FormFactor::Watch));
        let c: Vec<&str> = candidates(&devices[2], &devices, &links_of(&views())).iter().map(|d| d.udid.as_str()).collect();
        assert_eq!(c, vec!["watch2"], "linked watch and car are left out, and the tablet never fits");
    }

    #[test]
    fn pairing_two_phones_without_a_kind_explains_the_refusal_with_plans_error() {
        let (a, b) = (dev("p1", FormFactor::Phone), dev("p2", FormFactor::Phone));
        let e = explain(&a, &b, None).expect_err("two phones");
        let want = link::plan(None, &[candidate(&a), candidate(&b)]).expect_err("same rule");
        assert_eq!(e, want);
        assert!(e.contains("p1 is a phone and p2 is a phone"), "{e}");
        assert_eq!(explain(&a, &dev("w", FormFactor::Watch), None), Ok(LinkKind::WatchPhone));
    }

    #[test]
    fn an_unknown_platform_is_skipped() {
        let mut v = views();
        v.push(view("l3", "watch-phone", LinkState::Active, vec![member("plan9", "phone", "phone"), member("plan9", "watch", "watch")]));
        let devices = list();
        let links = links_of(&v);
        assert_eq!(links.len(), 3, "the unknown platform's members get no entry");
        assert_eq!(groups(&devices, &links).len(), 2);
        assert_eq!(tethers(&devices, &v).len(), 2);
        assert_eq!(chips(&devices[2], &links, &Reasons::new()).len(), 2);
    }
}
