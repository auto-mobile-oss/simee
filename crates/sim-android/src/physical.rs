//! Physical Android devices: the phones and tablets the host's adb lists (`adb devices -l`),
//! described from one `getprop` shell each (#3485). The parsing is `sim_core::adb_devices`'s; this
//! runs adb and builds the `DeviceInfo`s. It runs the SDK's adb, so it needs no native transport.
use std::process::Command;
use std::time::Duration;

use sim_core::adb_devices::{self, AdbDevice, PROPS_COMMAND, State, Transport};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::Kind;
use sim_core::platform::Platform;

use crate::apps::{Adb, output_within};
use crate::{Android, Device};

/// How long adb gets for the list, and for each phone's `getprop`.
const LIMIT: Duration = Duration::from_secs(10);

/// One physical device adb lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicalDevice {
    /// `physical: true`; the UDID is the adb serial.
    pub info: DeviceInfo,
    /// adb's state for it.
    pub state: State,
    /// What to do about a state that blocks use (`unauthorized`, `offline`, `no permissions`).
    pub hint: Option<&'static str>,
    /// How the serial reaches the device.
    pub transport: Transport,
}

impl Android {
    /// The physical devices the SDK's adb lists: every row but an emulator's (its `emulator-<port>`
    /// serial, or a TCP serial on a port a running emulator owns). A phone in state `device` is
    /// described from its `getprop`; a row in any other state is listed with its hint and no props
    /// read. Empty when the SDK has no adb or the list can't be read (it isn't in `devices()`'s hot
    /// path, #2502).
    pub fn physical_devices(&self) -> Vec<PhysicalDevice> {
        let Some((adb, rows)) = self.physical_rows() else { return Vec::new() };
        rows.into_iter().map(|row| describe(&adb, row)).collect()
    }

    /// The physical rows of `adb devices -l` and the adb that listed them: one adb call, no getprop.
    fn physical_rows(&self) -> Option<(std::path::PathBuf, Vec<AdbDevice>)> {
        let adb = self.env.sdk_adb()?;
        let Ok((true, text, _)) = output_within(Command::new(&adb).args(["devices", "-l"]), LIMIT, "adb devices -l") else { return None };
        let owned: Vec<u16> = self.running().iter().map(|r| r.adb_port).collect();
        let rows = adb_devices::parse_devices(&text)
            .into_iter()
            .filter(|row| row.transport().is_physical() && !owned_by_emulator(row, &owned))
            .collect();
        Some((adb, rows))
    }

    /// The serial of the physical device whose adb serial is `query` (case-insensitive), as adb
    /// spells it: one `adb devices -l` and no getprop. What the API's `device` routes to a phone
    /// by (#2116): by serial only, never by model.
    pub fn physical_serial(&self, query: &str) -> Option<String> {
        let (_, rows) = self.physical_rows()?;
        rows.into_iter().find(|r| r.serial.eq_ignore_ascii_case(query)).map(|r| r.serial)
    }

    /// The physical device `query` names, by serial or by adb's model (`Pixel_6` or `Pixel 6`),
    /// case-insensitive. The match is found in the list first and only that row's props are read,
    /// so a miss costs one `adb devices -l` and no getprop.
    pub(crate) fn physical_device(&self, query: &str) -> Option<Device> {
        let (adb, rows) = self.physical_rows()?;
        let by_serial = rows.iter().position(|r| r.serial.eq_ignore_ascii_case(query));
        let at = by_serial.or_else(|| {
            let mut named = rows.iter().enumerate().filter(|(_, r)| {
                r.model.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(query) || m.replace('_', " ").eq_ignore_ascii_case(query))
            });
            match (named.next(), named.next()) {
                (Some((i, _)), None) => Some(i),
                _ => None,
            }
        })?;
        let found = describe(&adb, rows.into_iter().nth(at)?);
        Some(Device { info: found.info, avd: None, load_error: None, running: None })
    }
}

/// Whether a TCP row is the adb port of a running emulator (`localhost:5555`).
fn owned_by_emulator(row: &AdbDevice, ports: &[u16]) -> bool {
    if row.transport() != Transport::Tcp {
        return false;
    }
    let Some((host, port)) = row.serial.rsplit_once(':') else { return false };
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    loopback && port.parse::<u16>().is_ok_and(|p| ports.contains(&p))
}

fn describe(adb: &std::path::Path, row: AdbDevice) -> PhysicalDevice {
    let ready = row.state == State::Device;
    let props = if ready {
        let bound = Adb::bound(adb.to_path_buf(), row.serial.clone());
        bound.shell(PROPS_COMMAND, LIMIT).map(|t| adb_devices::parse_props(&t)).unwrap_or_default()
    } else {
        Default::default()
    };
    let name = props.model.clone().or_else(|| row.model.as_ref().map(|m| m.replace('_', " "))).unwrap_or_else(|| row.serial.clone());
    // Only a phone, tablet or foldable is a physical device ([`Kind::physical`]); anything else
    // the characteristics name (a watch, a TV) stays a phone-class row without a form factor.
    let kind = ready.then(|| Kind::physical(Platform::Android, props.form_factor()).ok()).flatten();
    let info = DeviceInfo {
        udid: row.serial.clone(),
        name,
        state: if ready { DeviceState::Booted } else { DeviceState::Unknown },
        runtime_id: props.api_level.map(|n| format!("android-{n}")).unwrap_or_default(),
        device_type_id: row.device.clone().unwrap_or_else(|| "physical".into()),
        available: ready,
        platform: Platform::Android,
        form_factor: kind.map(|k| k.form_factor),
        sub_platform: kind.map(|k| k.sub_platform),
        runner: None,
        physical: true,
    };
    PhysicalDevice { info, hint: row.hint(), transport: row.transport(), state: row.state }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::AdbRig;
    use sim_core::form_factor::FormFactor;

    const ROWS: &str = "R58M123ABC             device usb:1-1 product:beyond1 model:SM_G973F device:beyond1 transport_id:3\n\
192.168.1.5:5555       device product:oriole model:Pixel_6 device:oriole transport_id:4\n\
emulator-5554          device product:sdk_gphone64 model:sdk_gphone64 device:emu64 transport_id:1\n\
ZY22  unauthorized usb:1-3 transport_id:6\n\
0123456789ABCDEF       no permissions (user in plugdev group; are your udev rules wrong?); see [http://developer.android.com/tools/device.html] usb:1-2 transport_id:8\n";

    fn rig(tag: &str) -> AdbRig {
        let rig = AdbRig::new(tag);
        rig.fake.devices(ROWS);
        rig.fake.props("R58M123ABC", "34\nSM-G973F\ndefault\n");
        rig.fake.props("192.168.1.5:5555", "34\nPixel Tablet\ntablet,nosdcard\n");
        rig
    }

    #[test]
    fn physical_lists_usb_and_wifi_phones_from_getprop() {
        let rig = rig("physical-list");
        let found = rig.android.physical_devices();
        let usb = found.iter().find(|d| d.info.udid == "R58M123ABC").expect("usb phone");
        assert!(usb.info.physical && usb.info.available);
        assert_eq!((usb.info.name.as_str(), usb.info.runtime_id.as_str()), ("SM-G973F", "android-34"));
        assert_eq!(usb.info.form_factor, Some(FormFactor::Phone));
        assert_eq!(usb.transport, Transport::Usb);
        let wifi = found.iter().find(|d| d.info.udid == "192.168.1.5:5555").expect("wifi tablet");
        assert!(wifi.info.physical);
        assert_eq!((wifi.info.name.as_str(), wifi.info.form_factor), ("Pixel Tablet", Some(FormFactor::Tablet)));
        assert_eq!(wifi.transport, Transport::Tcp);
    }

    #[test]
    fn physical_skips_emulator_serials() {
        let rig = rig("physical-emu");
        let found = rig.android.physical_devices();
        assert!(found.iter().all(|d| d.info.udid != "emulator-5554"));
        assert_eq!(found.len(), 4);
    }

    #[test]
    fn physical_lists_blocked_rows_with_a_hint_and_reads_no_props() {
        let rig = rig("physical-blocked");
        let found = rig.android.physical_devices();
        let unauthorized = found.iter().find(|d| d.info.udid == "ZY22").expect("unauthorized row");
        assert_eq!(unauthorized.state, State::Unauthorized);
        assert!(unauthorized.hint.is_some_and(|h| h.contains("RSA")));
        assert!(!unauthorized.info.available && unauthorized.info.physical);
        assert_eq!(unauthorized.info.form_factor, None);
        let denied = found.iter().find(|d| d.info.udid == "0123456789ABCDEF").expect("no permissions row");
        assert!(denied.hint.is_some_and(|h| h.contains("plugdev")));
        let log = std::fs::read_to_string(rig.root.join("sdk/platform-tools/adb.log")).expect("adb log");
        assert!(!log.contains("-s ZY22") && !log.contains("-s 0123456789ABCDEF"), "no getprop for a blocked row:\n{log}");
        assert_eq!(log.lines().filter(|l| l.contains("getprop")).count(), 2, "one getprop shell per ready phone:\n{log}");
    }

    #[test]
    fn a_tcp_serial_on_a_running_emulators_adb_port_is_the_emulators() {
        let rows = adb_devices::parse_devices("localhost:5555 device\n192.168.1.5:5555 device\nemulator-5554 device\n");
        assert!(owned_by_emulator(&rows[0], &[5555]));
        assert!(!owned_by_emulator(&rows[0], &[5557]));
        assert!(!owned_by_emulator(&rows[1], &[5555]), "a LAN phone on 5555 is not an emulator");
        assert!(!owned_by_emulator(&rows[2], &[5555]));
    }

    #[test]
    fn physical_device_resolves_by_serial() {
        let rig = rig("physical-resolve");
        let device = rig.android.device("R58M123ABC").expect("usb serial resolves");
        assert!(device.info.physical);
        assert_eq!(device.info.name, "SM-G973F");
        assert!(device.avd.is_none() && device.running.is_none());
        let by_model = rig.android.device("Pixel 6").expect("model resolves");
        assert_eq!(by_model.info.udid, "192.168.1.5:5555");
    }

    #[test]
    fn physical_serial_matches_a_serial_alone() {
        let rig = rig("physical-serial");
        assert_eq!(rig.android.physical_serial("r58m123abc").as_deref(), Some("R58M123ABC"));
        assert_eq!(rig.android.physical_serial("ZY22").as_deref(), Some("ZY22"), "a blocked row still names its device");
        assert_eq!(rig.android.physical_serial("Pixel 6"), None, "a model isn't a serial");
        assert_eq!(rig.android.physical_serial("emulator-5554"), None, "an emulator isn't physical");
        let log = std::fs::read_to_string(rig.root.join("sdk/platform-tools/adb.log")).unwrap_or_default();
        assert!(!log.contains("getprop"), "a serial lookup read props:\n{log}");
    }

    #[test]
    fn a_physical_phone_gets_adb_on_its_serial_and_a_blocked_one_says_why() {
        let rig = rig("physical-adb");
        let phone = rig.android.device("R58M123ABC").expect("usb serial resolves");
        let adb = phone.adb(&rig.android).expect("adb for a ready phone");
        assert_eq!(adb.serial, "R58M123ABC");
        assert!(adb.native.is_none(), "simee's own client is emu's alone");
        assert_eq!(phone.adb_stock(&rig.android).expect("stock adb").serial, "R58M123ABC");
        let blocked = rig.android.device("ZY22").expect("blocked serial resolves");
        let err = blocked.adb(&rig.android).expect_err("an unauthorized phone has no adb");
        assert!(err.contains("ZY22") && err.contains("adb devices"), "{err}");
    }

    #[test]
    fn a_miss_runs_no_getprop() {
        let rig = rig("physical-miss");
        assert!(rig.android.device("NOPE").is_err());
        let log = std::fs::read_to_string(rig.root.join("sdk/platform-tools/adb.log")).unwrap_or_default();
        assert!(!log.contains("getprop"), "a miss read props:\n{log}");
    }

    #[test]
    fn a_hit_reads_props_of_that_phone_alone() {
        let rig = rig("physical-hit");
        rig.android.device("R58M123ABC").expect("resolves");
        let log = std::fs::read_to_string(rig.root.join("sdk/platform-tools/adb.log")).expect("adb log");
        assert_eq!(log.lines().filter(|l| l.contains("getprop")).count(), 1, "{log}");
        assert!(log.contains("-s R58M123ABC"), "{log}");
    }

    #[test]
    fn physical_is_empty_without_an_sdk_adb() {
        let rig = rig("physical-none");
        std::fs::remove_file(rig.root.join("sdk/platform-tools/adb")).expect("remove adb");
        assert!(rig.android.physical_devices().is_empty());
    }
}
