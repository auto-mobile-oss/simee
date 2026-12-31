//! `simee-api-engine`'s `forward::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::Client;
    pub(super) use crate::table::methods;
    pub(super) use crate::transport::{self, Stream};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::forward::*;
    pub(super) use std::path::Path;
    pub(super) use std::sync::OnceLock;
    pub(super) use std::time::{Duration, Instant};
}
use of_source::*;

#[test]
fn the_methods_run_in_the_caller_are_pinned() {
    crate::table::register_table();
    // Changing this list changes which process owns a device's emulator, proxy or audio
    // helper: see `IN_CALLER`.
    assert_eq!(
        IN_CALLER,
        [
            "boot",
            "boot_many",
            "network_shape",
            "network_state",
            "network_flows",
            "network_stats",
            "network_har",
            "network_replay",
            "network_mock",
            "network_mocks",
            "network_breakpoints",
            "network_paused",
            "network_release",
            "network_inspect",
            "network_clear",
            "audio_capture_start",
            "audio_capture_stop",
            "audio_mute",
            "audio_state",
            "storage",
            "reclaim",
            "tooling_cleanup",
            "tooling_check",
            "tooling_setup_plan",
            "tooling_setup",
            "tooling_xcode"
        ]
    );
    for m in IN_CALLER {
        assert!(methods().iter().any(|(name, ..)| name == m), "`{m}` is a method");
        assert!(!forwards(m));
    }
    for m in ["identity", "devices", "tap", "screenshot", "launch", "exec", "create", "shutdown"] {
        assert!(forwards(m), "{m}");
    }
}

#[test]
fn the_recorders_methods_never_use_the_server_handshake_and_are_not_in_caller() {
    crate::table::register_table();
    // They resolve the device's owner through its lock (`record::OWNER_ROUTED`), whichever
    // process that is: forwarding them to "a matching server" would start a second recorder.
    assert_eq!(
        crate::record::OWNER_ROUTED,
        [
            "record_start",
            "record_stop",
            "record_status",
            "record_mark",
            "record_track_append",
            "record_ring",
            "record_save",
            "recording_delete"
        ],
        "the owner's methods are pinned"
    );
    for m in crate::record::OWNER_ROUTED {
        assert!(methods().iter().any(|(name, ..)| *name == m), "`{m}` is a method");
        assert!(!forwards(m), "`{m}` resolves its owner, not a server");
        assert!(!IN_CALLER.contains(&m), "`{m}` is not run in the caller either");
    }
    // The file-reading ones stay in the caller's hands: any matching server answers them the same.
    for m in ["recordings", "recording", "recording_files", "recording_hold", "recording_release"] {
        assert!(forwards(m), "{m}");
    }
    // The owner's internal call is not a method at all.
    assert!(!methods().iter().any(|(name, ..)| *name == crate::record::FEED));
}

#[test]
fn every_byte_of_the_method_table_and_where_a_text_ends_count() {
    let texts = ["screenshot", "device, path?", "The screen as a PNG."];
    let h = hash_texts(texts);
    for (i, text) in texts.iter().enumerate() {
        for at in 0..text.len() {
            let changed = format!("{}~{}", &text[..at], &text[at + 1..]);
            let mut other = texts;
            other[i] = &changed;
            assert_ne!(hash_texts(other), h, "text {i} byte {at}");
        }
    }
    assert_ne!(hash_texts(["ab", "c"]), hash_texts(["a", "bc"]));
    assert_ne!(hash_texts(["a", ""]), hash_texts(["a"]));
    assert_ne!(hash_texts(["a\0"]), hash_texts(["a"]));
}

#[test]
fn identity_names_this_build_executable_and_environment() {
    crate::table::register_table();
    let id = identity();
    assert_eq!(id["version"], env!("CARGO_PKG_VERSION"));
    assert!(id["build"].as_str().is_some_and(|b| b.starts_with(concat!(env!("CARGO_PKG_VERSION"), "+"))));
    assert_eq!(id["app"], "simee", "never null");
    assert_eq!(id["state_dir"].as_str().map(std::path::PathBuf::from), crate::state_dir());
    assert!(id["exe"].as_str().is_some_and(|e| e.contains(':')));
    assert_eq!(id["env"].as_str().map(str::len), Some(16));
    assert_ne!(fnv(["a", "b"]), fnv(["ab"]), "parts are delimited");
    let mut s = crate::Session::default();
    let mut answer = crate::call_method(&mut s, "identity", &Value::Null).expect("identity");
    assert_eq!(answer.as_object_mut().and_then(|a| a.remove("table_hash")), Some(json!(crate::table_hash::table_hash())));
    assert_eq!(answer, *id);
}

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

#[test]
fn path_and_client_only_variables_dont_change_the_environment() {
    let base = [("HOME", "/Users/u"), ("DEVELOPER_DIR", "/Applications/Xcode.app/Contents/Developer"), ("ANDROID_HOME", "/sdk")];
    let empty = sim_core::scratch::Scratch::new("simee-env-empty");
    std::fs::create_dir_all(&empty).expect("dir");
    let path = |dirs: &[&Path]| std::env::join_paths(dirs).expect("path");
    let ours = environment_of(env(&base), Some(&path(&[&empty])));
    // A shim directory in front (pyenv), and the client's own switches: the same environment.
    let shim = sim_core::scratch::Scratch::new("simee-env-shim");
    std::fs::create_dir_all(&shim).expect("dir");
    let mut with_client = env(&base);
    with_client.extend(env(&[
        ("SIMEE_SOCKET", "/tmp/x.sock"),
        ("SIMEE_REQUIRE_SERVER", "1"),
        ("SIMEE_AUTOSTART", "1"),
        ("SIMEE_E2E_UDID", "U"),
        // A trace of the server's calls only observes them (#2738).
        ("SIMEE_CALL_TRACE", "/tmp/calls.jsonl"),
        ("SIMEE_CALL_SPANS", "/tmp/spans.jsonl"),
        ("SIMEE_CALL_SPANS_TEXT", "Home"),
        // So do its logs (#4242).
        ("SIMEE_LOG_DIR", "/var/log/simee"),
        ("PYENV", "1"),
    ]));
    assert_eq!(environment_of(with_client, Some(&path(&[&shim, &empty]))), ours);
    // Order doesn't matter.
    let mut reversed = env(&base);
    reversed.reverse();
    assert_eq!(environment_of(reversed, Some(&path(&[&empty]))), ours);
    // What a method reads does.
    for (k, v) in [("DEVELOPER_DIR", "/Library/Developer/CommandLineTools"), ("ANDROID_HOME", "/other"), ("HOME", "/Users/v")] {
        let mut changed = env(&base);
        changed.retain(|(key, _)| key != k);
        changed.push((k.to_owned(), v.to_owned()));
        assert_ne!(environment_of(changed, Some(&path(&[&empty]))), ours, "{k}");
    }
    for (k, v) in [("ANDROID_AVD_HOME", "/avd"), ("EMU_BIN", "/emu"), ("SIMEE_NETSHAPE", "/p"), ("TMPDIR", "/t/")] {
        let mut more = env(&base);
        more.push((k.to_owned(), v.to_owned()));
        assert_ne!(environment_of(more, Some(&path(&[&empty]))), ours, "{k}");
    }
    // An `adb` that PATH now finds (the Android backend falls back to it) does too.
    let adb = shim.join("adb");
    std::fs::write(&adb, "#!/bin/sh\n").expect("adb");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    assert_ne!(environment_of(env(&base), Some(&path(&[&shim, &empty]))), ours, "adb on PATH");
}

/// A minimal 64-bit Mach-O header with `cmds` (cmd, payload) load commands.
fn macho(cmds: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (cmd, payload) in cmds {
        body.extend(cmd.to_le_bytes());
        body.extend((8 + payload.len() as u32).to_le_bytes());
        body.extend(payload);
    }
    let mut image = Vec::new();
    for word in [0xfeed_facf, 0x0100_000c, 0, 2, cmds.len() as u32, body.len() as u32, 0, 0] {
        image.extend(u32::to_le_bytes(word));
    }
    image.extend(body);
    image
}

#[test]
fn the_macho_uuid_is_read_from_the_load_commands() {
    let uuid: Vec<u8> = (1..=16).collect();
    let image = macho(&[(0x19, vec![0; 64]), (0x1b, uuid.clone()), (0x2, vec![0; 16])]);
    assert_eq!(macho_uuid(&image).map(|u| u.to_vec()), Some(uuid.clone()));
    assert_eq!(macho_uuid(&macho(&[(0x19, vec![0; 64])])), None, "no LC_UUID");
    assert_eq!(macho_uuid(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"), None, "not Mach-O");
    assert_eq!(macho_uuid(&image[..40]), None, "truncated");
    // A universal file: the first slice's.
    let mut fat = Vec::new();
    for word in [0xcafe_babe_u32, 1, 0x0100_000c, 0, 4096, image.len() as u32, 14] {
        fat.extend(word.to_be_bytes());
    }
    assert_eq!(fat_first_offset(&fat), Some(4096));
    let dir = sim_core::scratch::Scratch::new("simee-fat");
    let path = dir.join("fat");
    fat.resize(4096, 0);
    fat.extend(&image);
    std::fs::write(&path, &fat).expect("write");
    assert_eq!(macho_uuid_of(&path), Some("0102030405060708090a0b0c0d0e0f10".to_owned()));
}

#[cfg(target_os = "macos")]
#[test]
fn a_macos_executable_is_known_by_its_uuid_and_a_copy_matches() {
    crate::table::register_table();
    let exe = std::env::current_exe().expect("exe");
    let uuid = macho_uuid_of(&exe).expect("the linker writes LC_UUID");
    assert_eq!(identity()["exe"], json!(format!("macho-uuid:{uuid}")));
    // A copy (a new inode, as a relink of the same code makes) has the same identity.
    let dir = sim_core::scratch::Scratch::new("simee-exe-copy");
    let copy = dir.join("copy");
    std::fs::copy(&exe, &copy).expect("copy");
    assert_eq!(macho_uuid_of(&copy), Some(uuid));
}
