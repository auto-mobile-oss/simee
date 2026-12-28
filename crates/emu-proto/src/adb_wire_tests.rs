use super::*;

/// A header as recorded from adb: the host's `OKAY(1, 2)` with no payload.
const OKAY_1_2: [u8; 24] = [
    0x4f, 0x4b, 0x41, 0x59, // OKAY
    0x01, 0x00, 0x00, 0x00, // arg0
    0x02, 0x00, 0x00, 0x00, // arg1
    0x00, 0x00, 0x00, 0x00, // length
    0x00, 0x00, 0x00, 0x00, // checksum
    0xb0, 0xb4, 0xbe, 0xa6, // magic
];

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
}

#[test]
fn commands_are_their_four_letters_little_endian() {
    for (c, name) in [
        (A_SYNC, "SYNC"),
        (A_CNXN, "CNXN"),
        (A_OPEN, "OPEN"),
        (A_OKAY, "OKAY"),
        (A_CLSE, "CLSE"),
        (A_WRTE, "WRTE"),
        (A_AUTH, "AUTH"),
        (A_STLS, "STLS"),
    ] {
        assert_eq!(c.to_le_bytes(), name.as_bytes(), "{name}");
        assert_eq!(command_name(c), name);
    }
}

#[test]
fn a_message_encodes_as_adb_sends_it() {
    assert_eq!(Message::new(A_OKAY, 1, 2, Vec::new()).encode(), OKAY_1_2);
    let wrte = Message::new(A_WRTE, 7, 9, b"ab".to_vec()).encode();
    assert_eq!(&wrte[..4], b"WRTE");
    assert_eq!(&wrte[12..16], &2u32.to_le_bytes(), "length");
    assert_eq!(&wrte[16..20], &(0x61u32 + 0x62).to_le_bytes(), "checksum: the bytes' sum");
    assert_eq!(&wrte[20..24], &(A_WRTE ^ 0xffff_ffff).to_le_bytes(), "magic");
    assert_eq!(&wrte[24..], b"ab");
}

#[test]
fn the_checksum_is_the_byte_sum_and_wraps() {
    assert_eq!(checksum(b""), 0);
    assert_eq!(checksum(&[0xff; 4]), 4 * 0xff);
    assert_eq!(checksum(&vec![0xff; 17_000_000]), 0xffu32.wrapping_mul(17_000_000));
}

#[test]
fn the_decoder_waits_for_whole_messages_split_anywhere() {
    let a = Message::new(A_WRTE, 3, 4, b"hello".to_vec());
    let b = Message::new(A_CLSE, 3, 4, Vec::new());
    let wire = [a.encode(), b.encode()].concat();
    for split in 0..wire.len() {
        let mut d = Decoder::default();
        let mut got = Vec::new();
        for part in [&wire[..split], &wire[split..]] {
            d.feed(part);
            while let Some(m) = d.message().expect("decodes") {
                got.push(m);
            }
        }
        assert_eq!(got, [a.clone(), b.clone()], "split at {split}");
    }
}

#[test]
fn the_decoder_refuses_bad_magic_long_payloads_and_bad_sums_when_checking() {
    let mut bytes = OKAY_1_2;
    bytes[20] ^= 1;
    let mut d = Decoder::default();
    d.feed(&bytes);
    assert!(matches!(d.message(), Err(WireError::BadMagic { .. })));

    let mut d = Decoder { max_payload: 4, ..Decoder::default() };
    d.feed(&Message::new(A_WRTE, 1, 1, vec![0; 5]).encode());
    assert_eq!(d.message(), Err(WireError::TooLong { len: 5, max: 4 }));

    let mut wire = Message::new(A_WRTE, 1, 1, b"x".to_vec()).encode();
    wire[16] = 0; // checksum zeroed, as a peer that skips sums sends it
    let mut lax = Decoder::default();
    lax.feed(&wire);
    assert_eq!(lax.message().expect("unchecked").expect("message").payload, b"x");
    let mut strict = Decoder { check: true, ..Decoder::default() };
    strict.feed(&wire);
    assert_eq!(strict.message(), Err(WireError::BadChecksum { want: 0, got: 0x78 }));
}

/// An API 35 `google_apis` image's banner under simee's emu, rebuilt from the guest's properties
/// and `adb features` (adbd lists the features last; a NUL may end it).
const DEVICE_BANNER: &str = "device::ro.product.name=sdk_gphone64_arm64;ro.product.model=sdk_gphone64_arm64;ro.product.device=emu64a;features=shell_v2,cmd,stat_v2,ls_v2,fixed_push_mkdir,apex,abb,fixed_push_symlink_timestamp,abb_exec,remount_shell,track_app,sendrecv_v2,sendrecv_v2_brotli,sendrecv_v2_lz4,sendrecv_v2_zstd,sendrecv_v2_dry_run_send,devicetracker_proto_format,devraw,app_info\0";

fn signer(sig: &'static [u8]) -> impl FnMut(&[u8]) -> Vec<u8> {
    move |token: &[u8]| {
        assert_eq!(token.len(), TOKEN_SIZE);
        sig.to_vec()
    }
}

#[test]
fn the_handshake_signs_the_token_and_comes_online() {
    let mut h = Handshake::default();
    let cnxn = h.start();
    assert_eq!((cnxn.command, cnxn.arg0, cnxn.arg1), (A_CNXN, VERSION, MAX_PAYLOAD));
    assert_eq!(Handshake::offering(SMALL_PAYLOAD).start().arg1, SMALL_PAYLOAD);
    assert_eq!(cnxn.payload, b"host::features=shell_v2,cmd,stat_v2");

    let mut sign = signer(b"SIG");
    let token = Message::new(A_AUTH, AUTH_TOKEN, 0, vec![7; TOKEN_SIZE]);
    assert_eq!(h.on(token, &mut sign, "KEY", true), Ok(Step::Send(Message::new(A_AUTH, AUTH_SIGNATURE, 0, b"SIG".to_vec()))));
    let online = h.on(Message::new(A_CNXN, 0x0100_0001, 256 * 1024, DEVICE_BANNER.as_bytes().to_vec()), &mut sign, "KEY", true);
    let Ok(Step::Online(device)) = online else { panic!("{online:?}") };
    assert_eq!((device.version, device.max_payload), (0x0100_0001, 256 * 1024));
    assert!(device.has("shell_v2") && device.has("stat_v2") && !device.has("delayed_ack"));
    assert!(!device.checks_sums());
    assert!(!device.banner.ends_with('\0'));
}

#[test]
fn an_insecure_device_answers_cnxn_at_once_and_an_old_one_has_sums_checked() {
    let mut h = Handshake::default();
    let mut sign = signer(b"");
    let step = h.on(Message::new(A_CNXN, 0x0100_0000, 4096, b"device::".to_vec()), &mut sign, "KEY", true);
    let Ok(Step::Online(device)) = step else { panic!("{step:?}") };
    assert!(device.checks_sums());
    assert!(device.features().is_empty());
}

#[test]
fn a_refused_signature_offers_the_key_once_or_refuses_when_told_not_to() {
    let token = || Message::new(A_AUTH, AUTH_TOKEN, 0, vec![1; TOKEN_SIZE]);
    let mut sign = signer(b"SIG");
    let mut h = Handshake::default();
    assert!(matches!(h.on(token(), &mut sign, "KEY user@host", true), Ok(Step::Send(m)) if m.arg0 == AUTH_SIGNATURE));
    assert_eq!(
        h.on(token(), &mut sign, "KEY user@host", true),
        Ok(Step::Send(Message::new(A_AUTH, AUTH_RSAPUBLICKEY, 0, b"KEY user@host\0".to_vec())))
    );
    assert!(matches!(h.on(token(), &mut sign, "KEY user@host", true), Err(WireError::Refused(_))));

    let mut quiet = Handshake::default();
    let _ = quiet.on(token(), &mut sign, "KEY", false);
    assert!(matches!(quiet.on(token(), &mut sign, "KEY", false), Err(WireError::Refused(_))), "no key offered, no prompt");
}

#[test]
fn the_handshake_refuses_tls_odd_tokens_and_stream_messages() {
    let mut sign = signer(b"");
    assert!(matches!(Handshake::default().on(Message::new(A_STLS, 1, 0, Vec::new()), &mut sign, "", true), Err(WireError::Refused(_))));
    assert!(matches!(
        Handshake::default().on(Message::new(A_AUTH, AUTH_TOKEN, 0, vec![0; 5]), &mut sign, "", true),
        Err(WireError::Unexpected(_))
    ));
    assert!(matches!(Handshake::default().on(Message::new(A_OKAY, 1, 1, Vec::new()), &mut sign, "", true), Err(WireError::Unexpected(_))));
}

#[test]
fn a_stream_opens_reads_writes_with_one_write_in_flight_and_closes() {
    let (mut s, open) = Stream::open(5, "shell,v2,raw:echo hi");
    assert_eq!(open, Message::new(A_OPEN, 5, 0, b"shell,v2,raw:echo hi\0".to_vec()));
    assert!(s.write(b"x").is_err(), "nothing goes before the device opens it");

    assert_eq!(s.on(Message::new(A_OKAY, 40, 5, Vec::new())), Ok(Event::Opened));
    assert_eq!(s.remote, Some(40));
    assert_eq!(s.write(b"in").expect("write"), Message::new(A_WRTE, 5, 40, b"in".to_vec()));
    assert!(s.write(b"more").is_err(), "the last write is unacknowledged");
    assert_eq!(s.on(Message::new(A_OKAY, 40, 5, Vec::new())), Ok(Event::Writable));
    assert!(s.write(b"more").is_ok());

    assert_eq!(
        s.on(Message::new(A_WRTE, 40, 5, b"out".to_vec())),
        Ok(Event::Data { bytes: b"out".to_vec(), ack: Message::new(A_OKAY, 5, 40, Vec::new()) })
    );
    assert_eq!(s.on(Message::new(A_CLSE, 4, 4, Vec::new())), Ok(Event::Other), "another stream's late close");
    assert_eq!(s.on(Message::new(A_CLSE, 40, 5, Vec::new())), Ok(Event::Closed));
    assert!(s.closed);
    assert_eq!(s.close(), Message::new(A_CLSE, 5, 40, Vec::new()));
}

#[test]
fn a_refused_open_is_a_close_before_okay() {
    let (mut s, _) = Stream::open(1, "nosuchservice:");
    assert_eq!(s.on(Message::new(A_CLSE, 0, 1, Vec::new())), Ok(Event::Closed));
    assert_eq!(s.remote, None);
}

#[test]
fn a_stream_refuses_connection_level_messages_and_strangers_writes() {
    let (mut s, _) = Stream::open(1, "sync:");
    assert!(s.on(Message::new(A_CNXN, 1, 1, Vec::new())).is_err());
    s.on(Message::new(A_OKAY, 9, 1, Vec::new())).expect("opened");
    assert!(s.on(Message::new(A_WRTE, 8, 1, Vec::new())).is_err(), "a write from a remote id that isn't this stream's");
}

#[test]
fn shell_v2_packets_round_trip_split_anywhere() {
    let wire = [
        ShellPacket::encode(shell_id::STDOUT, b"out\n"),
        ShellPacket::encode(shell_id::STDERR, b"err\n"),
        ShellPacket::encode(shell_id::STDOUT, b""),
        ShellPacket::encode(shell_id::EXIT, &[3]),
    ]
    .concat();
    assert_eq!(&wire[..5], &[1, 4, 0, 0, 0]);
    for split in 0..wire.len() {
        let (mut r, mut out) = (ShellReader::default(), ShellOutput::default());
        for part in [&wire[..split], &wire[split..]] {
            r.feed(part);
            while let Some(p) = r.packet() {
                out.take(p);
            }
        }
        assert_eq!(out, ShellOutput { stdout: b"out\n".to_vec(), stderr: b"err\n".to_vec(), exit: Some(3) }, "split at {split}");
    }
}

#[test]
fn the_shell_service_is_raw_v2_where_spoken() {
    assert_eq!(shell_service("ls -l", true), "shell,v2,raw:ls -l");
    assert_eq!(shell_service("ls -l", false), "shell:ls -l");
}

#[test]
fn the_package_service_is_abb_exec_then_exec_cmd_then_none() {
    let device = |features: &str| Device { version: VERSION, max_payload: MAX_PAYLOAD, banner: format!("device::features={features}") };
    let args: Vec<String> = ["install", "-r", "-S", "42"].map(String::from).to_vec();
    assert_eq!(
        package_service(&device("shell_v2,cmd,abb_exec"), &args).as_deref(),
        Some(["abb_exec:package", "install", "-r", "-S", "42"].join("\0").as_str())
    );
    assert_eq!(package_service(&device("shell_v2,cmd"), &args).as_deref(), Some("exec:cmd package install -r -S 42"));
    assert_eq!(package_service(&device("shell_v2"), &args), None, "Android 6 and older push the file instead");
}

#[test]
fn sync_requests_are_id_length_and_data() {
    assert_eq!(sync::stat("/sdcard").expect("stat"), b"STAT\x07\0\0\0/sdcard");
    assert_eq!(sync::send("/data/local/tmp/a", 0o100_644).expect("send"), b"SEND\x17\0\0\0/data/local/tmp/a,33188");
    assert_eq!(sync::recv("/x").expect("recv"), b"RECV\x02\0\0\0/x");
    assert_eq!(sync::data(b"abc"), b"DATA\x03\0\0\0abc");
    assert_eq!(sync::done(0x0102_0304), b"DONE\x04\x03\x02\x01");
    assert_eq!(sync::quit(), b"QUIT\0\0\0\0");
    assert!(sync::recv(&"a".repeat(sync::PATH_MAX + 1)).is_err());
}

#[test]
fn sync_replies_parse_split_anywhere() {
    let wire = [
        b"STAT".to_vec(),
        0o040_771u32.to_le_bytes().to_vec(),
        4096u32.to_le_bytes().to_vec(),
        7u32.to_le_bytes().to_vec(),
        b"DATA\x02\0\0\0hi".to_vec(),
        b"DONE\0\0\0\0".to_vec(),
        b"OKAY\0\0\0\0".to_vec(),
        b"FAIL\x06\0\0\0denied".to_vec(),
    ]
    .concat();
    let want = [
        sync::Reply::Stat { mode: 0o040_771, size: 4096, mtime: 7 },
        sync::Reply::Data(b"hi".to_vec()),
        sync::Reply::Done,
        sync::Reply::Okay,
        sync::Reply::Fail("denied".into()),
    ];
    for split in 0..wire.len() {
        let mut r = sync::Reader::default();
        let mut got = Vec::new();
        for part in [&wire[..split], &wire[split..]] {
            r.feed(part);
            while let Some(reply) = r.reply().expect("parses") {
                got.push(reply);
            }
        }
        assert_eq!(got, want, "split at {split}");
    }
    let mut bad = sync::Reader::default();
    bad.feed(b"WHAT\0\0\0\0");
    assert!(bad.reply().is_err());
}

#[test]
fn the_public_key_line_matches_what_adb_keygen_wrote() {
    // `adb keygen` made this key (testdata/adb-testkey.pub; its user@host replaced).
    let modulus = hex(include_str!("../testdata/adb-testkey.modulus.hex").trim());
    let line = include_str!("../testdata/adb-testkey.pub").trim();
    assert_eq!(public_key_line(&modulus, 65537, "test@simee").as_deref(), Some(line));
}

#[test]
fn only_a_2048_bit_odd_modulus_has_an_android_public_key() {
    let modulus = hex(include_str!("../testdata/adb-testkey.modulus.hex").trim());
    assert!(android_public_key(&modulus, 65537).is_some());
    assert!(android_public_key(&modulus[1..], 65537).is_none(), "2040 bits");
    let mut even = modulus.clone();
    *even.last_mut().expect("byte") &= 0xfe;
    assert!(android_public_key(&even, 65537).is_none());
    let mut leading_zero = vec![0];
    leading_zero.extend_from_slice(&modulus);
    assert_eq!(android_public_key(&leading_zero, 65537), android_public_key(&modulus, 65537), "a DER integer's sign byte");
}

#[test]
fn pow2_mod_agrees_with_small_numbers() {
    for n in [3u32, 7, 1_000_003, 0xffff_fffb] {
        for bits in [0usize, 1, 31, 32, 33, 64, 100] {
            let want = (0..bits).fold(1u64 % u64::from(n), |x, _| (x * 2) % u64::from(n));
            assert_eq!(pow2_mod(bits, &[n]), [want as u32], "2^{bits} mod {n}");
        }
    }
}

#[test]
fn adbds_handshake_messages_come_with_zero_sums_and_decode_unchecked() {
    // adbd answered simee's `CNXN` (version 0x01000001) with an `AUTH` token whose checksum field
    // is 0: it skips sums from the first reply on, before its own `CNXN` says its version.
    let mut wire = Message::new(A_AUTH, AUTH_TOKEN, 0, vec![0x5a; TOKEN_SIZE]).encode();
    wire[16..20].copy_from_slice(&[0; 4]);
    let mut d = Decoder::default();
    d.feed(&wire);
    assert_eq!(d.message().expect("unchecked").map(|m| (m.command, m.arg0)), Some((A_AUTH, AUTH_TOKEN)));
}

#[test]
fn a_shell_packet_of_the_largest_length_waits_instead_of_overflowing() {
    // `5 + len` overflows a 32-bit usize (the website's wasm build); the length is counted in u64.
    let mut r = ShellReader::default();
    r.feed(&[1, 0xff, 0xff, 0xff, 0xff, b'x']);
    assert_eq!(r.packet(), None, "waits for the rest");
    let mut r = ShellReader::default();
    r.feed(&ShellPacket::encode(shell_id::STDOUT, b"ok"));
    assert_eq!(r.packet().map(|p| p.data), Some(b"ok".to_vec()));
}
