//! Account-free Wear OS pairing on a rooted `google_apis` phone (#1230, from #424's device
//! research): no companion app, no Play Store, no Google account. What it reads and which guest
//! commands it builds; `sim-android` runs them over adb. Pure.
//!
//! The phone's Play services refuse to start Wear without a companion app, unless its private
//! Phenotype flag [`FLAG`] (package [`FLAG_PACKAGE`]) is true. With the flag set, a server row in
//! the Wearable module's `connectionconfig.db` (network, role server) makes it listen on port
//! 5601; the watch's own Play services dials that through the usual bridge
//! ([`crate::wear::COMPANION_PORT`]). Both the flag and the table are GMS internals: a GMS update
//! or a server-side flag sync can undo or break them, and every step here is a plain command that
//! can be run again.
//!
//! Every command runs as root through `su 0` (which `google_apis` images have): the command is
//! one `sh -c` argument, quoted here, and nothing a caller supplies reaches it.

use crate::wear::{GMS_PACKAGE, PairingStatus, Peer};

/// The Phenotype configuration package the flag lives in.
pub const FLAG_PACKAGE: &str = "com.google.android.gms.wearable";
/// The flag that lets Play services run Wear without a companion app.
pub const FLAG: &str = "may_run_without_wearable_app";
/// The Wearable module's connection table, which the server row goes in.
pub const CONNECTION_DB: &str = "/data/data/com.google.android.gms/databases/connectionconfig.db";
/// The row's `name`.
pub const ROW_NAME: &str = "emulator";
/// `connectionType` of a network connection and `role` of a server, as the watch's own
/// configuration is a network connection with role 1 (client).
const NETWORK: u8 = 2;
const SERVER: u8 = 2;
/// The Wearable service Play services answers `dumpsys` for.
pub const SERVICE: &str = "com.google.android.gms/com.google.android.gms.wearable.service.WearableService";

/// `script` as one command a guest shell runs as root.
pub fn as_root(script: &str) -> String {
    format!("su 0 sh -c '{}'", script.replace('\'', r"'\''"))
}

/// Whether root works: prints the uid, which is `0`.
pub const ROOT_COMMAND: &str = "su 0 id -u";
/// Prints the path of `sqlite3` when the guest has one.
pub const SQLITE_COMMAND: &str = "command -v sqlite3";
/// Counts the Wearable service in Play services' package record: non-zero when the module is there.
pub const MODULE_COMMAND: &str = "dumpsys package com.google.android.gms | grep -c WearableService";

/// The `am broadcast` that sets (or, with `false`, resets) the flag's override in Play services'
/// `phenotype.db`. Setting it twice is the same override.
pub fn flag_command(value: bool) -> String {
    as_root(&format!(
        "am broadcast -a com.google.android.gms.phenotype.FLAG_OVERRIDE --es package {FLAG_PACKAGE} --es user '*' \
         --esa flags {FLAG} --esa values {value} --esa types boolean {GMS_PACKAGE}"
    ))
}

/// Stops Play services, which keeps the connection table open: the row is written while it is down.
/// It starts again by itself, and `wear::STATUS_COMMAND` (a broadcast it receives) makes it.
pub fn stop_gms_command() -> String {
    format!("am force-stop {GMS_PACKAGE}")
}

/// The statement that adds the server row, once: a second run finds the row and adds nothing.
pub fn insert_sql() -> String {
    format!(
        "insert into connectionConfigurations(name,pairedBtAddress,connectionType,role,connectionEnabled) \
         select '{ROW_NAME}','',{NETWORK},{SERVER},1 where not exists \
         (select 1 from connectionConfigurations where connectionType={NETWORK} and role={SERVER});"
    )
}

/// How many server rows there are.
pub fn count_sql() -> String {
    format!("select count(*) from connectionConfigurations where connectionType={NETWORK} and role={SERVER};")
}

/// The statement that removes the server row (all of its kind: the table holds one).
pub fn delete_sql() -> String {
    format!("delete from connectionConfigurations where connectionType={NETWORK} and role={SERVER};")
}

/// Runs `sql` against the connection table as root.
pub fn sqlite_command(sql: &str) -> String {
    as_root(&format!("sqlite3 {CONNECTION_DB} \"{sql}\""))
}

/// The server row's count in what [`count_sql`] printed; `None` when it printed no number.
pub fn parse_count(out: &str) -> Option<u32> {
    out.lines().rev().find_map(|l| l.trim().parse().ok())
}

/// The command that prints the Wearable service's state.
pub fn dump_command() -> String {
    format!("dumpsys activity service {SERVICE}")
}

/// What a guest's Wearable service dump says of its connections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WearableDump {
    /// Some line says `IsConnected=true`.
    pub connected: bool,
    /// Each `PeerNodeId`, in the order printed.
    pub peers: Vec<String>,
}

/// Reads [`dump_command`]'s output: lines `IsConnected=true` and `PeerNodeId=<node>` (`:` also
/// separates), anywhere and with any indentation. Anything else is skipped.
pub fn parse_dump(out: &str) -> WearableDump {
    let mut dump = WearableDump::default();
    for line in out.lines() {
        for field in line.split([',', ' ']) {
            let Some((key, value)) = field.split_once(['=', ':']) else { continue };
            // `Connection[IsConnected=true`: the key is the last word.
            match key.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("") {
                "IsConnected" if value.trim().trim_end_matches(']') == "true" => dump.connected = true,
                "PeerNodeId" if crate::wear::node_id(value.trim().trim_end_matches(']')).is_ok() && value.trim() != "null" => {
                    dump.peers.push(value.trim().trim_end_matches(']').to_owned());
                }
                _ => {}
            }
        }
    }
    dump
}

impl WearableDump {
    /// The pairing status this dump amounts to: the connection state applies to each peer.
    pub fn status(&self) -> PairingStatus {
        PairingStatus {
            local: None,
            peers: self.peers.iter().map(|n| Peer { node: Some(n.clone()), connected: self.connected, enabled: true }).collect(),
        }
    }

    /// Whether it lists `node` as a connected peer.
    pub fn has_connected(&self, node: &str) -> bool {
        self.connected && self.peers.iter().any(|p| p.eq_ignore_ascii_case(node))
    }
}

/// What the preflight reads of the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The Play Store is installed: the image can't be rooted.
    pub play_store: bool,
    /// Play services is installed.
    pub gms: bool,
    /// `su 0` runs as uid 0.
    pub root: bool,
    /// The guest has `sqlite3`.
    pub sqlite: bool,
    /// Play services has the Wearable service.
    pub wearable_module: bool,
}

/// Every reason the phone can't pair account-free, each with the fix; empty when it can.
pub fn preflight(phone: &str, f: &Facts) -> Vec<String> {
    let mut out = Vec::new();
    if f.play_store {
        out.push(format!("{phone} has the Play Store (a Play image can't be rooted): use a google_apis image"));
    }
    if !f.gms {
        out.push(format!("{phone} has no Google Play services: use a google_apis image"));
    } else if !f.wearable_module {
        out.push(format!("Google Play services on {phone} has no Wearable module: update it, or use a newer google_apis image"));
    }
    if !f.root {
        out.push(format!("{phone} gives no root (`su 0`): use a google_apis (userdebug) image"));
    }
    if !f.sqlite {
        out.push(format!("{phone} has no sqlite3 to write the connection row with: use a google_apis image"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok() -> Facts {
        Facts { play_store: false, gms: true, root: true, sqlite: true, wearable_module: true }
    }

    #[test]
    fn a_rooted_google_apis_phone_passes() {
        assert!(preflight("Pixel", &ok()).is_empty());
    }

    #[test]
    fn each_missing_piece_says_why() {
        let f = Facts { play_store: true, gms: true, root: false, sqlite: false, wearable_module: false };
        let why = preflight("Pixel", &f);
        assert_eq!(why.len(), 4, "{why:?}");
        assert!(why[0].contains("Play Store") && why[1].contains("Wearable") && why[2].contains("root") && why[3].contains("sqlite3"));
        assert!(preflight("P", &Facts { gms: false, ..ok() })[0].contains("no Google Play services"));
    }

    #[test]
    fn the_flag_broadcast_names_the_package_flag_and_value() {
        let c = flag_command(true);
        assert!(c.starts_with("su 0 sh -c 'am broadcast -a com.google.android.gms.phenotype.FLAG_OVERRIDE"), "{c}");
        assert!(c.contains("--es package com.google.android.gms.wearable"));
        assert!(c.contains("--esa flags may_run_without_wearable_app --esa values true --esa types boolean com.google.android.gms"));
        assert!(flag_command(false).contains("--esa values false"));
        // The wildcard user survives the two shells: one quote level for `su`, one for `am`.
        assert!(c.contains(r"--es user '\''*'\''"), "{c}");
    }

    #[test]
    fn the_row_is_inserted_only_when_none_exists() {
        let sql = insert_sql();
        assert!(sql.contains("select 'emulator','',2,2,1 where not exists"));
        assert!(sql.contains("connectionType=2 and role=2"));
        let c = sqlite_command(&sql);
        assert!(c.starts_with("su 0 sh -c 'sqlite3 /data/data/com.google.android.gms/databases/connectionconfig.db \""));
        assert!(!c.contains("'emulator'") || c.contains(r"'\''emulator'\''"), "single quotes are escaped for the outer shell: {c}");
    }

    #[test]
    fn count_and_delete_name_the_server_rows() {
        assert!(count_sql().contains("count(*)") && count_sql().contains("connectionType=2 and role=2"));
        assert!(delete_sql().starts_with("delete from connectionConfigurations where connectionType=2 and role=2"));
        assert_eq!(parse_count("1\n"), Some(1));
        assert_eq!(parse_count("Error: no such table\n"), None);
        assert_eq!(parse_count(""), None);
    }

    #[test]
    fn the_dump_is_read_for_connection_and_peers() {
        let out = "WearableService:\n  Connection[IsConnected=true, PeerNodeId=abc123, Type=network]\n  PeerNodeId: null\n";
        let d = parse_dump(out);
        assert_eq!(d, WearableDump { connected: true, peers: vec!["abc123".into()] });
        assert!(d.has_connected("ABC123"));
        assert!(!d.has_connected("other"));
        let s = d.status();
        assert!(s.is_connected("abc123"));
        let down = parse_dump("IsConnected=false\nPeerNodeId=abc123\n");
        assert!(!down.connected && !down.has_connected("abc123") && !down.status().is_connected("abc123"));
        assert_eq!(parse_dump("Unable to find service"), WearableDump::default());
    }
}
