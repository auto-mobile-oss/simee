//! netsimd's TCP packet stream, the transport emu's `bluetooth` port uses to join a netsimd
//! (#435; docs/research/bluetooth.md, "netsimd's packet stream"). Pure: emu does the I/O.
//!
//! What netsimd 1.0.23 (SDK emulator 37.2.13) speaks on `--tcp-port` (`tcp.port` in its ini file),
//! found against a running netsimd:
//!
//! - Every frame both ways is a big-endian `u32` length and that many bytes.
//! - The first frame from the client is an `InitInfo` in JSON: the device and its chip. netsimd
//!   makes a device of it (as the stock emulator's gRPC `StreamPackets` does) with the address it
//!   names, so an AVD keeps its address, and with it its bonds, across boots.
//! - Every frame after it is one H4 packet (a type byte, then the HCI packet), the same bytes the
//!   guest's `bt_vhci_forwarder` writes to the port.
//! - netsimd deletes the device when the connection closes, and shuts itself down once it has no
//!   devices (after `--idle-shutdown-timeout`), or when none joined within `--startup-timeout`.
//!
//! Each netsimd is one *instance*: its ini file is `netsim.ini` (the stock emulators' shared one)
//! or `netsim_<N>.ini`, in the host's temporary directory. emu derives the instance from a group
//! name ([`instance_for_group`]), so devices in one group see each other and no one else.

use serde::{Deserialize, Serialize};

/// The largest frame a reader takes: an HCI packet is at most a few KiB (an ACL packet of
/// 1023 bytes on stock's controller, an event of 255), so anything bigger is a broken stream.
pub const MAX_FRAME: usize = 64 << 10;

/// The first instance number a group gets; groups take `FIRST_INSTANCE..FIRST_INSTANCE + INSTANCES`.
/// Below it are the numbers people pick by hand (`netsimd --instance 1`).
pub const FIRST_INSTANCE: u32 = 1000;
/// How many instance numbers groups spread over. netsimd's default raw HCI port is
/// `6401 + instance`, so the range stays clear of 16-bit wrap-around.
pub const INSTANCES: u32 = 9000;

/// The file in a device's state directory (`<avd>/simee/`) that says which netsimd its Bluetooth
/// joined: a [`Joined`], written by emu when it joins. emu removes it at the start of every boot,
/// not at exit (a crash couldn't), so a stopped device may still have one: only a running
/// device's file is current, and readers check that it runs (`sim-api`'s links do).
pub const JOINED_FILE: &str = "netsim.json";

/// One frame: the length, then `payload`.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Splits a byte stream into frames, across reads.
#[derive(Default)]
pub struct Deframer {
    buf: Vec<u8>,
}

impl Deframer {
    /// The whole frames `data` completes; an error for a frame longer than [`MAX_FRAME`] (the
    /// stream is broken and has to be dropped).
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>, String> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        while let Some(head) = self.buf.get(..4) {
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            if len > MAX_FRAME {
                self.buf.clear();
                return Err(format!("netsimd sent a frame of {len} bytes (at most {MAX_FRAME})"));
            }
            if self.buf.len() < 4 + len {
                break;
            }
            out.push(self.buf[4..4 + len].to_vec());
            self.buf.drain(..4 + len);
        }
        Ok(out)
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// `BB:BB:BB:00:00:01`.
pub fn format_address(a: [u8; 6]) -> String {
    a.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// The address `s` writes as [`format_address`] does (any case).
pub fn parse_address(s: &str) -> Result<[u8; 6], String> {
    let bad = || "a Bluetooth address is six hex bytes, like F0:F1:F2:F3:F4:F5".to_owned();
    let mut a = [0; 6];
    let mut parts = s.split(':');
    for b in &mut a {
        let p = parts.next().filter(|p| p.len() == 2 && p.bytes().all(|c| c.is_ascii_hexdigit())).ok_or_else(bad)?;
        *b = u8::from_str_radix(p, 16).map_err(|_| bad())?;
    }
    if parts.next().is_some() { Err(bad()) } else { Ok(a) }
}

/// `a` as the init frame names it: netsimd takes the address's bytes in HCI's order (least
/// significant first), so a guest whose address is `BB:BB:BB:1C:93:F7` is named `F7:93:1C:BB:BB:BB`
/// (found on a device: named the other way, the guest reported itself reversed).
pub fn wire_address(a: [u8; 6]) -> String {
    let mut r = a;
    r.reverse();
    format_address(r)
}

/// What a device tells netsimd about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The device's name in netsim (the AVD's name).
    pub name: String,
    /// The Bluetooth chip's public address, as the guest reports it.
    pub address: [u8; 6],
    /// What emu is (`simee-emu`) and its version.
    pub version: String,
    pub sdk_version: String,
    pub build_id: String,
    pub variant: String,
    pub arch: String,
    pub avd_path: String,
}

/// The first frame: the device and its Bluetooth chip, as netsimd's `InitInfo` (every field is
/// required, empty strings are fine).
pub fn init_frame(d: &DeviceInfo) -> Vec<u8> {
    let init = serde_json::json!({
        "chip_info": {
            "name": d.name,
            "chip": {
                "kind": "BLUETOOTH",
                "id": "0",
                "name": "bluetooth",
                "manufacturer": "simee",
                "product_name": "emu",
                "address": wire_address(d.address),
            },
            "device_info": {
                "id": d.name,
                "name": d.name,
                "kind": "EMULATOR",
                "version": d.version,
                "sdk_version": d.sdk_version,
                "build_id": d.build_id,
                "variant": d.variant,
                "arch": d.arch,
                "avd_path": d.avd_path,
            },
        },
        "transport_type": "H4",
    });
    frame(init.to_string().as_bytes())
}

/// A netsimd's ini file: what it listens on, and its process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ini {
    pub pid: Option<u32>,
    /// The packet stream ([`frame`]s).
    pub tcp_port: Option<u16>,
    pub grpc_port: Option<u16>,
    pub hci_port: Option<u16>,
}

/// `key=value` lines; unknown keys and lines that don't parse are skipped.
pub fn parse_ini(text: &str) -> Ini {
    let mut ini = Ini::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "pid" => ini.pid = v.parse().ok(),
            "tcp.port" => ini.tcp_port = v.parse().ok(),
            "grpc.port" => ini.grpc_port = v.parse().ok(),
            "hci.port" => ini.hci_port = v.parse().ok(),
            _ => {}
        }
    }
    ini
}

/// The ini file's name for `instance` (`None`: the stock emulators' shared netsimd).
pub fn ini_name(instance: Option<u32>) -> String {
    match instance {
        None | Some(0) => "netsim.ini".into(),
        Some(n) => format!("netsim_{n}.ini"),
    }
}

/// Whether `group` can name a netsim group: 1 to 64 of `A-Z a-z 0-9 . _ -`.
pub fn check_group(group: &str) -> Result<(), String> {
    if group.is_empty() || group.len() > 64 || !group.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
        return Err(format!("`{group}` isn't a netsim group name (1 to 64 letters, digits, `.`, `_` or `-`)"));
    }
    Ok(())
}

/// The netsimd instance a group's devices share: stable for the name, in
/// `FIRST_INSTANCE..FIRST_INSTANCE + INSTANCES`.
pub fn instance_for_group(group: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in group.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    FIRST_INSTANCE + h % INSTANCES
}

/// The arguments emu starts a group's netsimd with: its instance, a packet stream on a free port,
/// no CLI gRPC, logs on stderr, and an idle shutdown long enough for a member to reboot.
pub fn netsimd_args(instance: u32, idle_shutdown_ms: u64) -> Vec<String> {
    vec![
        "--instance".into(),
        instance.to_string(),
        "--tcp-port".into(),
        "0".into(),
        "--no-cli-ui".into(),
        "--logtostderr".into(),
        "--idle-shutdown-timeout".into(),
        idle_shutdown_ms.to_string(),
        "--startup-timeout".into(),
        "30000".into(),
    ]
}

/// Which netsimd a device's Bluetooth joined ([`JOINED_FILE`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Joined {
    /// The group: a link's id, or the name `-bt-netsim` gave.
    pub group: String,
    pub instance: u32,
    /// netsimd's process.
    pub pid: u32,
    /// The packet stream's port.
    pub tcp_port: u16,
    /// The device's Bluetooth address in netsim (`BB:BB:BB:..`).
    pub address: String,
    /// emu's process.
    pub emu_pid: u32,
    /// Whether this emu started that netsimd (rather than joining one that ran).
    #[serde(default)]
    pub started: bool,
}

/// [`Joined`] as its file has it.
pub fn joined_text(j: &Joined) -> String {
    let mut t = serde_json::to_string(j).unwrap_or_default();
    t.push('\n');
    t
}

/// A [`JOINED_FILE`]'s contents; `None` when it doesn't parse.
pub fn parse_joined(text: &str) -> Option<Joined> {
    serde_json::from_str(text).ok()
}

/// [`group_from_links`] for a member's `links.json` text: only records that name `avd` (any case)
/// as an Android member count (a clone's copied file names its original).
pub fn group_from_links_file(text: &str, avd: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(text).ok()?;
    let records: Vec<crate::link::Record> = doc["links"]
        .as_array()?
        .iter()
        .filter_map(|v| serde_json::from_value::<crate::link::Record>(v.clone()).ok())
        .filter(|r| r.check().is_ok() && r.has(crate::platform::Platform::Android, avd))
        .collect();
    group_from_links(&crate::link::merge(records))
}

/// The group a device's links put its Bluetooth in: the id of its first `bt-netsim` link that is
/// not a tombstone.
pub fn group_from_links(records: &[crate::link::Record]) -> Option<String> {
    records.iter().find(|r| !r.is_tombstone() && r.mechanism == crate::link::BT_NETSIM).map(|r| r.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_as_they_print() {
        let a = [0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0x05];
        assert_eq!(parse_address(&format_address(a)), Ok(a));
        assert_eq!(parse_address("f0:f1:f2:f3:f4:05"), Ok(a));
        for bad in ["", "F0", "F0:F1:F2:F3:F4", "F0:F1:F2:F3:F4:F5:F6", "F0:F1:F2:F3:F4:+5", "F0:F1:F2:F3:F4:F", "F0-F1-F2-F3-F4-F5"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn frames_round_trip_across_split_reads() {
        let mut d = Deframer::default();
        let a = frame(&[1, 3, 0x0c, 0]);
        assert_eq!(a, [0, 0, 0, 4, 1, 3, 0x0c, 0]);
        let mut stream = a.clone();
        stream.extend(frame(&[4, 0x0e, 4, 1, 3, 0x0c, 0]));
        assert!(d.push(&stream[..3]).expect("test").is_empty());
        assert_eq!(d.push(&stream[3..10]).expect("test"), vec![vec![1, 3, 0x0c, 0]]);
        assert_eq!(d.push(&stream[10..]).expect("test"), vec![vec![4, 0x0e, 4, 1, 3, 0x0c, 0]]);
        assert_eq!(d.push(&frame(&[])).expect("test"), vec![Vec::<u8>::new()], "an empty frame is a frame");
    }

    #[test]
    fn an_oversized_frame_breaks_the_stream() {
        let mut d = Deframer::default();
        let e = d.push(&[0x7b, 0x22, 0x63, 0x68]).expect_err("JSON read as a length");
        assert!(e.contains("at most"), "{e}");
    }

    #[test]
    fn the_init_frame_is_netsimds_init_info() {
        let d = DeviceInfo { name: "glasses".into(), address: [0xBB, 0xBB, 0xBB, 0, 0, 0x41], ..DeviceInfo::default() };
        let f = init_frame(&d);
        let len = u32::from_be_bytes([f[0], f[1], f[2], f[3]]) as usize;
        assert_eq!(len, f.len() - 4);
        let v: serde_json::Value = serde_json::from_slice(&f[4..]).expect("test");
        assert_eq!(v["chip_info"]["name"], "glasses");
        assert_eq!(v["chip_info"]["chip"]["kind"], "BLUETOOTH");
        assert_eq!(v["chip_info"]["chip"]["address"], "41:00:00:BB:BB:BB", "HCI's byte order: the guest reads BB:BB:BB:00:00:41");
        // netsimd refuses an InitInfo missing any of these.
        for k in ["id", "name", "kind", "version", "sdk_version", "build_id", "variant", "arch", "avd_path"] {
            assert!(v["chip_info"]["device_info"][k].is_string(), "{k}");
        }
        for k in ["id", "name", "manufacturer", "product_name"] {
            assert!(v["chip_info"]["chip"][k].is_string(), "{k}");
        }
    }

    #[test]
    fn ini_files_parse_as_netsimd_writes_them() {
        let ini = parse_ini("grpc.port=53978\npid=17732\nhci.port=6444\ntcp.port=53979\n");
        assert_eq!(ini, Ini { pid: Some(17732), tcp_port: Some(53979), grpc_port: Some(53978), hci_port: Some(6444) });
        assert_eq!(parse_ini("garbage\ntcp.port=x\n"), Ini::default());
        assert_eq!(ini_name(None), "netsim.ini");
        assert_eq!(ini_name(Some(1234)), "netsim_1234.ini");
    }

    #[test]
    fn groups_map_to_stable_instances_in_range() {
        let a = instance_for_group("lnk-0011aabb");
        assert_eq!(a, instance_for_group("lnk-0011aabb"));
        assert_ne!(a, instance_for_group("lnk-0011aabc"));
        for g in ["a", "lnk-ffffffff", "farm-7", "x".repeat(64).as_str()] {
            let i = instance_for_group(g);
            assert!((FIRST_INSTANCE..FIRST_INSTANCE + INSTANCES).contains(&i), "{g}: {i}");
            assert!(6401 + i <= u32::from(u16::MAX), "netsimd's default HCI port fits");
        }
        assert!(check_group("lnk-0011aabb").is_ok());
        for bad in ["", "a b", "a/b", &"x".repeat(65)] {
            assert!(check_group(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_group_is_the_first_bluetooth_links_id() {
        use crate::link::{Params, Record, RecordMember};
        let rec = |id: &str, mechanism: &str, removed: bool| Record {
            id: id.into(),
            kind: "headset-phone".into(),
            mechanism: mechanism.into(),
            rev: 1,
            members: vec![
                RecordMember { platform: "android".into(), device: "glasses".into(), role: "headset".into() },
                RecordMember { platform: "android".into(), device: "pixel".into(), role: "phone".into() },
            ],
            params: Params { removed, ..Params::default() },
            since: None,
        };
        assert_eq!(group_from_links(&[rec("lnk-00000001", "net-forward", false)]), None);
        assert_eq!(group_from_links(&[rec("lnk-00000002", "bt-netsim", true)]), None, "a tombstone isn't a link");
        assert_eq!(
            group_from_links(&[rec("lnk-00000001", "net-forward", false), rec("lnk-00000003", "bt-netsim", false)]),
            Some("lnk-00000003".into())
        );
    }

    #[test]
    fn netsimd_starts_private_with_a_packet_stream() {
        let a = netsimd_args(1234, 5000);
        assert_eq!(a[..4], ["--instance", "1234", "--tcp-port", "0"]);
        assert!(a.contains(&"--no-cli-ui".to_string()) && a.contains(&"5000".to_string()));
    }

    #[test]
    fn joined_round_trips() {
        let j = Joined {
            group: "g".into(),
            instance: 1001,
            pid: 7,
            tcp_port: 9,
            address: "BB:BB:BB:00:00:01".into(),
            emu_pid: 8,
            started: true,
        };
        let back: Joined = serde_json::from_str(&serde_json::to_string(&j).expect("test")).expect("test");
        assert_eq!(back, j);
    }
}
