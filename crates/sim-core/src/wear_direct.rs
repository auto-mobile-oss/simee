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
//!
//! A Play Store image is a user build with no `su` and no `sqlite3`. It is set up during one
//! `emu -debug-boot` (#424, `emu_avd::debug_boot`), where `adb root` works: the same commands
//! then run with [`Root::Adbd`], and `sqlite3` is the userdebug image's, pushed to
//! [`PUSHED_SQLITE`]. [`PlayFacts`] and [`play_preflight`] decide whether a Play phone can.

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
    Root::Su.wrap(script)
}

/// How a phone's commands get root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    /// Through `su 0`: a `google_apis` (userdebug) image.
    Su,
    /// adbd itself runs as root (`adb root` during `emu -debug-boot`): a Play Store image.
    Adbd,
}

impl Root {
    /// `script` as one `sh -c` argument, run as root: the same quoting either way.
    pub fn wrap(self, script: &str) -> String {
        let quoted = script.replace('\'', r"'\''");
        match self {
            Root::Su => format!("su 0 sh -c '{quoted}'"),
            Root::Adbd => format!("sh -c '{quoted}'"),
        }
    }

    /// The command that prints `0` when root works.
    pub fn check_command(self) -> &'static str {
        match self {
            Root::Su => ROOT_COMMAND,
            Root::Adbd => "id -u",
        }
    }
}

/// Where the userdebug image's `sqlite3` is pushed on a Play phone for its debug boot.
pub const PUSHED_SQLITE: &str = "/data/local/tmp/simee-sqlite3";

/// Whether root works: prints the uid, which is `0`.
pub const ROOT_COMMAND: &str = "su 0 id -u";
/// Prints the path of `sqlite3` when the guest has one.
pub const SQLITE_COMMAND: &str = "command -v sqlite3";
/// Counts the Wearable service in Play services' package record: non-zero when the module is there.
pub const MODULE_COMMAND: &str = "dumpsys package com.google.android.gms | grep -c WearableService";

/// The `am broadcast` that sets (or, with `false`, resets) the flag's override in Play services'
/// `phenotype.db`. Setting it twice is the same override.
pub fn flag_command(value: bool) -> String {
    flag_command_as(Root::Su, value)
}

/// [`flag_command`] with root reached by `root`.
pub fn flag_command_as(root: Root, value: bool) -> String {
    root.wrap(&format!(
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

/// Where Play services keeps the Phenotype overrides the flag broadcast writes.
pub const PHENOTYPE_DB: &str = "/data/data/com.google.android.gms/databases/phenotype.db";

/// 1 when `phenotype.db`'s `flag_overrides` table has its `source` column: the upgrade a fresh
/// Play services makes on the first override (and loses that override with) is done.
pub fn phenotype_ready_sql() -> String {
    "select count(*) from pragma_table_info('flag_overrides') where name='source';".to_owned()
}

/// Runs [`phenotype_ready_sql`] as root, through the `sqlite3` at `sqlite`. Prints nothing useful
/// (no number) when the database or table isn't there yet.
pub fn phenotype_ready_command_as(root: Root, sqlite: &str) -> String {
    root.wrap(&format!("if [ -f {PHENOTYPE_DB} ]; then {sqlite} {PHENOTYPE_DB} \"{}\"; else echo {NO_DATABASE}; fi", phenotype_ready_sql()))
}

/// The statement that removes the server row (all of its kind: the table holds one).
pub fn delete_sql() -> String {
    format!("delete from connectionConfigurations where connectionType={NETWORK} and role={SERVER};")
}

/// Runs `sql` against the connection table as root.
pub fn sqlite_command(sql: &str) -> String {
    sqlite_command_as(Root::Su, "sqlite3", sql)
}

/// What [`sqlite_command_as`] prints when Play services hasn't made the table's database yet.
pub const NO_DATABASE: &str = "no connection database yet";

/// [`sqlite_command`] with root reached by `root`, through the `sqlite3` at `sqlite` (a path, or
/// a name the guest's PATH finds). It runs only on a database that exists: `sqlite3` would create
/// a missing one, owned by root, which Play services then can't open (it crashes starting Wear).
pub fn sqlite_command_as(root: Root, sqlite: &str, sql: &str) -> String {
    root.wrap(&format!("if [ -f {CONNECTION_DB} ]; then {sqlite} {CONNECTION_DB} \"{sql}\"; else echo {NO_DATABASE}; fi"))
}

/// The server row's count in what [`count_sql`] printed; `None` when it printed no number.
pub fn parse_count(out: &str) -> Option<u32> {
    out.lines().rev().find_map(|l| l.trim().parse().ok())
}

/// The command that prints the Wearable service's state.
pub fn dump_command() -> String {
    format!("dumpsys activity service {SERVICE}")
}

/// One connection in a Wearable service dump.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Connection {
    /// The `PeerNodeId`; `None` where there is none or it prints `null`.
    pub node: Option<String>,
    /// The `EmulatorAddr` (what the peer is reached at), when printed.
    pub addr: Option<String>,
    /// `IsConnected=true`.
    pub connected: bool,
}

/// What a guest's Wearable service dump says of its connections, one entry per connection: with
/// two watches on one phone the state of one says nothing of the other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WearableDump {
    pub connections: Vec<Connection>,
}

/// The value of each `key` field on `line`: `Key=value`, `Key: value`, `Key = value`, anywhere
/// (inside `Connection[...]` too). A value ends at a space, comma or closing bracket.
fn fields<'a>(line: &'a str, key: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = line[from..].find(key) {
        let start = from + at;
        let end = start + key.len();
        from = end;
        if line[..start].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let rest = line[end..].trim_start();
        let Some(rest) = rest.strip_prefix(['=', ':']) else { continue };
        let rest = rest.trim_start();
        let len = rest.find(|c: char| c.is_whitespace() || matches!(c, ',' | ']' | '}' | ')' | ';')).unwrap_or(rest.len());
        out.push(&rest[..len]);
    }
    out
}

/// Reads [`dump_command`]'s output: `IsConnected`, `PeerNodeId` and `EmulatorAddr` fields, written
/// `Key=value` or `Key: value`, with any indentation, on one line (`Connection[...]`) or on the
/// lines of a block. A field that repeats one already in the entry, or a blank line, starts the
/// next entry. Anything else is skipped.
pub fn parse_dump(out: &str) -> WearableDump {
    let mut dump = WearableDump::default();
    let mut cur = Connection::default();
    let mut seen = [false; 3];
    let flush = |dump: &mut WearableDump, cur: &mut Connection, seen: &mut [bool; 3]| {
        if *seen != [false; 3] {
            dump.connections.push(std::mem::take(cur));
        }
        *seen = [false; 3];
    };
    for line in out.lines() {
        if line.trim().is_empty() {
            flush(&mut dump, &mut cur, &mut seen);
            continue;
        }
        let found = [fields(line, "IsConnected"), fields(line, "PeerNodeId"), fields(line, "EmulatorAddr")];
        for (i, values) in found.iter().enumerate() {
            for value in values {
                if seen[i] {
                    flush(&mut dump, &mut cur, &mut seen);
                }
                seen[i] = true;
                let value = value.trim();
                match i {
                    0 => cur.connected = value.eq_ignore_ascii_case("true"),
                    1 if value != "null" && crate::wear::node_id(value).is_ok() => cur.node = Some(value.to_owned()),
                    2 if value != "null" && !value.is_empty() => cur.addr = Some(value.to_owned()),
                    _ => {}
                }
            }
        }
    }
    flush(&mut dump, &mut cur, &mut seen);
    dump
}

/// Whether `addr`, as a dump prints a peer's address, names the emulator `serial`
/// (`emulator-5556`): the serial itself, or an address ending in its console port.
fn addr_is(addr: &str, serial: &str) -> bool {
    addr.eq_ignore_ascii_case(serial)
        || serial.rsplit_once('-').is_some_and(|(_, port)| !port.is_empty() && addr.ends_with(&format!(":{port}")))
}

impl WearableDump {
    /// The pairing status this dump amounts to: each connection with a node is a peer, with its
    /// own state.
    pub fn status(&self) -> PairingStatus {
        PairingStatus {
            local: None,
            peers: self
                .connections
                .iter()
                .filter(|c| c.node.is_some())
                .map(|c| Peer { node: c.node.clone(), connected: c.connected, enabled: true })
                .collect(),
        }
    }

    /// Whether any connection is up: what a watch, which has one phone, says of it.
    pub fn any_connected(&self) -> bool {
        self.connections.iter().any(|c| c.connected)
    }

    /// Whether it lists the watch as a connected peer: a connection to `node` (or, where it has
    /// no node, at the address of `serial`) that is up. Another watch's state doesn't count.
    pub fn has_connected(&self, node: &str, serial: &str) -> bool {
        self.connections.iter().any(|c| {
            c.connected
                && match (&c.node, &c.addr) {
                    (Some(n), _) => n.eq_ignore_ascii_case(node),
                    (None, Some(a)) => addr_is(a, serial),
                    (None, None) => false,
                }
        })
    }

    /// How many connections it lists.
    pub fn len(&self) -> usize {
        self.connections.len()
    }

    pub fn is_empty(&self) -> bool {
        self.connections.is_empty()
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

/// What a Play Store phone has for the account-free pairing through one debug boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayFacts {
    /// The watch's companion app is installed on the phone: pairing goes through it instead.
    pub companion_installed: bool,
    /// Play services is installed, and has the Wearable service.
    pub gms: bool,
    pub wearable_module: bool,
    /// Play services already listens on 5601: an earlier debug boot set it up, none is needed.
    pub serving: bool,
    /// Whether simee's emu can debug-boot it (`emu_avd::debug_boot::userdebug_image`): why not.
    pub debug_boot: Result<(), String>,
}

/// Every reason a Play phone can't be set up account-free, each with the fix; empty when it can.
pub fn play_preflight(phone: &str, f: &PlayFacts) -> Vec<String> {
    let mut out = Vec::new();
    if !f.gms {
        out.push(format!("{phone} has no Google Play services"));
    } else if !f.wearable_module {
        out.push(format!("Google Play services on {phone} has no Wearable module: update it"));
    }
    if !f.serving
        && let Err(why) = &f.debug_boot
    {
        out.push(format!("{phone} can't be debug-booted for its one setup boot: {why}"));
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
    fn a_play_phone_needs_play_services_and_a_debug_boot_unless_it_serves_already() {
        let ok = PlayFacts { companion_installed: false, gms: true, wearable_module: true, serving: false, debug_boot: Ok(()) };
        assert!(play_preflight("Pixel", &ok).is_empty());
        let no_image = PlayFacts { debug_boot: Err("no google_apis image: emu -provision 36 -tag google_apis".into()), ..ok.clone() };
        let why = play_preflight("Pixel", &no_image);
        assert!(why.len() == 1 && why[0].contains("debug-booted") && why[0].contains("emu -provision"), "{why:?}");
        assert!(play_preflight("Pixel", &PlayFacts { serving: true, ..no_image }).is_empty(), "set up once already");
        assert!(play_preflight("P", &PlayFacts { wearable_module: false, ..ok.clone() })[0].contains("Wearable module"));
        assert!(play_preflight("P", &PlayFacts { gms: false, ..ok })[0].contains("no Google Play services"));
    }

    #[test]
    fn adbd_root_runs_the_same_commands_without_su() {
        assert_eq!(Root::Adbd.wrap("echo 'a'"), "sh -c 'echo '\\''a'\\'''");
        assert_eq!(Root::Su.wrap("id"), "su 0 sh -c 'id'");
        assert_eq!(Root::Adbd.check_command(), "id -u");
        assert_eq!(Root::Su.check_command(), ROOT_COMMAND);
        let flag = flag_command_as(Root::Adbd, true);
        assert!(flag.starts_with("sh -c 'am broadcast") && flag.contains("--esa values true"), "{flag}");
        assert_eq!(flag_command(true), flag_command_as(Root::Su, true));
        let sql = sqlite_command_as(Root::Adbd, PUSHED_SQLITE, &count_sql());
        assert!(
            sql.starts_with("sh -c 'if [ -f ")
                && sql.contains("then /data/local/tmp/simee-sqlite3 /data/data/com.google.android.gms/databases/connectionconfig.db"),
            "{sql}"
        );
        assert_eq!(parse_count(NO_DATABASE), None, "a missing database is no count");
        assert_eq!(sqlite_command(&count_sql()), sqlite_command_as(Root::Su, "sqlite3", &count_sql()));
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
        let db = "/data/data/com.google.android.gms/databases/connectionconfig.db";
        assert!(c.starts_with(&format!("su 0 sh -c 'if [ -f {db} ]; then sqlite3 {db} \"")), "{c}");
        assert!(c.ends_with("; else echo no connection database yet; fi'"), "never creates the database: {c}");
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
        assert!(d.has_connected("ABC123", "emulator-5556") && d.any_connected());
        assert!(!d.has_connected("other", "emulator-5558"));
        assert!(d.status().is_connected("abc123"));
        let down = parse_dump("IsConnected=false\nPeerNodeId=abc123\n");
        assert!(!down.any_connected() && !down.has_connected("abc123", "emulator-5556") && !down.status().is_connected("abc123"));
        assert!(parse_dump("Unable to find service").is_empty());
    }

    #[test]
    fn each_watch_has_its_own_state() {
        let out = "Connection[IsConnected=true, PeerNodeId=aaa, EmulatorAddr=emulator-5556]\n\
                   Connection[IsConnected=false, PeerNodeId=bbb, EmulatorAddr=emulator-5558]\n";
        let d = parse_dump(out);
        assert_eq!(d.len(), 2);
        assert!(d.has_connected("aaa", "emulator-5556"));
        // The dropped watch is not carried by the one that is up.
        assert!(!d.has_connected("bbb", "emulator-5558"));
        let s = d.status();
        assert!(s.is_connected("aaa") && !s.is_connected("bbb"));
        // Only the other watch is connected: a new watch is not.
        let only_a = parse_dump("Connection[IsConnected=true, PeerNodeId=aaa]");
        assert!(!only_a.has_connected("ccc", "emulator-5560"));
    }

    #[test]
    fn a_block_form_and_spacing_variants_read_alike() {
        let block = "  Connection:\n    PeerNodeId : aaa\n    EmulatorAddr: 127.0.0.1:5556\n    IsConnected :  true\n\
                       Connection:\n    PeerNodeId = bbb\n    IsConnected = false\n";
        let d = parse_dump(block);
        assert_eq!(d.len(), 2, "{d:?}");
        assert_eq!(d.connections[0], Connection { node: Some("aaa".into()), addr: Some("127.0.0.1:5556".into()), connected: true });
        assert!(d.has_connected("aaa", "emulator-5556") && !d.has_connected("bbb", "emulator-5558"));
        let loose = parse_dump("Connection[ IsConnected = true ,PeerNodeId: ccc ]");
        assert!(loose.has_connected("ccc", "emulator-5560"), "{loose:?}");
        // Without a node, the address names the watch.
        let by_addr = parse_dump("IsConnected: true\nEmulatorAddr: 127.0.0.1:5556\n");
        assert!(by_addr.has_connected("n", "emulator-5556") && !by_addr.has_connected("n", "emulator-5558"));
        // A longer key that merely ends in a field name is not the field.
        assert!(parse_dump("WasIsConnected=true").is_empty());
    }
}
