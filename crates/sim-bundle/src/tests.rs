use super::*;
use std::time::Instant;

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sim-bundle-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).expect("scratch");
    d
}

/// A manifest's description, as a platform fills it in before [`export`].
fn header() -> Manifest {
    let image = AndroidImage {
        api: "36".into(),
        tag: "google_apis".into(),
        abi: "arm64-v8a".into(),
        revision: "7".into(),
        package: "system-images;android-36;google_apis;arm64-v8a".into(),
        files: [("system.img".to_owned(), hash(b"s"))].into_iter().collect(),
        fingerprint: "google/sdk_gphone64_arm64/emu64a:16/X/1:userdebug/dev-keys".into(),
    };
    Manifest {
        format: FORMAT,
        simee_version: "0.1.0".into(),
        platform: sim_core::platform::Platform::Android,
        device: Device { name: "pixel".into(), form_factor: Some("phone".into()) },
        identity: Identity::Android(image),
        captures: Captures { disks: true, ram: false },
        resume: COLD_BOOT.into(),
        secrets: vec![Secret { item: "simee/encryptionkey.img".into(), what: "key".into(), excludable: false }],
        guest_identity: GuestIdentity { on_import: "duplicated".into(), identifiers: vec!["ro.serialno".into()] },
        dropped: Vec::new(),
        chunk_size: 0,
        compression: String::new(),
        disks: Vec::new(),
        files: Vec::new(),
        tree: Vec::new(),
        links: Vec::new(),
        app: None,
    }
}

/// Zero chunks in [`sample_disk`]: more than the 16 MiB gap below which APFS fills a hole between
/// written blocks with zeros (measured on macOS 26), so the import's hole survives there too.
const ZEROS: u64 = 20;

/// A sparse disk: two identical data chunks, a hole, a short distinct tail.
fn sample_disk(dir: &Path) -> (PathBuf, Vec<u8>) {
    let c = CHUNK_SIZE as usize;
    let z = ZEROS as usize;
    let mut data = vec![0u8; (2 + z) * c + 1000];
    for (i, b) in data[..c].iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    data.copy_within(..c, c);
    data[(2 + z) * c..].fill(9);
    let path = dir.join("userdata.img");
    fs::write(&path, &data).expect("disk");
    (path, data)
}

fn contents(disk: &Path) -> Contents {
    Contents {
        disks: vec![("simee/userdata.img".into(), disk.to_path_buf())],
        files: vec![("config.ini".into(), b"AvdId=pixel\n".to_vec()), ("boot.prop".into(), Vec::new())],
    }
}

#[test]
fn manifests_round_trip_through_json() {
    let tmp = scratch("roundtrip");
    let (disk, _) = sample_disk(&tmp);
    let (m, _) = export(header(), &contents(&disk), &tmp.join("b"), &Options::default()).expect("export");
    let back = Manifest::parse(&m.to_json()).expect("parse");
    assert_eq!(back, m);
    let json: serde_json::Value = serde_json::from_slice(&m.to_json()).expect("json");
    assert_eq!(json["format"], 1);
    assert_eq!(json["identity"]["android"]["api"], "36");
    assert_eq!((json["captures"]["ram"].as_bool(), json["resume"].as_str()), (Some(false), Some("cold-boot")));
    assert!(json["disks"][0].get("base").is_none(), "no base, none written");
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn identical_chunks_are_stored_once_and_zeros_never() {
    let tmp = scratch("dedup");
    let (disk, data) = sample_disk(&tmp);
    let (m, s) = export(header(), &contents(&disk), &tmp.join("b"), &Options::default()).expect("export");
    let d = &m.disks[0];
    let c = CHUNK_SIZE;
    // chunk, same chunk, zeros (coalesced into one extent), tail.
    let shape: Vec<(u64, u64, bool)> = d.extents.iter().map(|e| (e.offset, e.len, e.zero)).collect();
    assert_eq!(shape, [(0, c, false), (c, c, false), (2 * c, ZEROS * c, true), ((2 + ZEROS) * c, 1000, false)]);
    assert_eq!(d.extents[0].hash, d.extents[1].hash);
    assert_eq!(d.blake3, hash(&data));
    assert_eq!((s.disk_bytes, s.zero_bytes), (data.len() as u64, ZEROS * c));
    // Distinct: one data chunk, the tail, config.ini (the empty boot.prop has none).
    assert_eq!((s.chunks, s.unique_chunks), (4, 3));
    let stored: Vec<_> =
        fs::read_dir(tmp.join("b/chunks")).expect("chunks").flatten().flat_map(|e| fs::read_dir(e.path()).expect("dir")).collect();
    assert_eq!(stored.len(), 3);
    assert!(s.compressed_bytes < c / 10, "patterned data compresses: {}", s.compressed_bytes);
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn both_forms_unpack_to_the_same_bytes_with_holes_kept() {
    let tmp = scratch("unpack");
    let (disk, data) = sample_disk(&tmp);
    let (m, s) = export(header(), &contents(&disk), &tmp.join("b.tar"), &Options { threads: 2, ..Options::default() }).expect("export tar");
    assert_eq!(s.form, "tar");
    assert_eq!(fs::metadata(tmp.join("b.tar")).expect("tar").len(), s.bundle_bytes);
    export(header(), &contents(&disk), &tmp.join("b"), &Options::default()).expect("export dir");
    // The archive's first entry is the manifest; then chunks only.
    let mut tar = TarReader::new(fs::File::open(tmp.join("b.tar")).expect("open"));
    assert_eq!(tar.next_entry(1 << 20).expect("entry").expect("first").0, MANIFEST);
    while let Some((name, _)) = tar.next_entry(2 << 20).expect("entry") {
        assert!(parse_chunk_name(&name).is_some(), "{name}");
    }
    for (src, out) in [("b.tar", "out-tar"), ("b", "out-dir")] {
        let r = Reader::open(&tmp.join(src)).expect("open");
        assert_eq!(r.manifest(), &m);
        let dest = tmp.join(out);
        fs::create_dir_all(&dest).expect("dest");
        let x = r.extract(&dest).expect("extract");
        assert_eq!(x.written_bytes, 2 * CHUNK_SIZE + 1000 + 12, "zeros are not written");
        assert_eq!(fs::read(dest.join("simee/userdata.img")).expect("disk"), data);
        assert_eq!(fs::read(dest.join("config.ini")).expect("config"), b"AvdId=pixel\n");
        assert_eq!(fs::read(dest.join("boot.prop")).expect("boot.prop"), b"");
        // Windows has no allocated size to read, and a copy there isn't sparse.
        #[cfg(unix)]
        {
            let blocks = sim_core::hostfs::allocated_bytes(&fs::metadata(dest.join("simee/userdata.img")).expect("meta"));
            assert!(blocks < data.len() as u64 - 16 * CHUNK_SIZE, "the zero chunks stay holes: {blocks} allocated");
        }
    }
    // Refuses to overwrite.
    assert!(matches!(export(header(), &contents(&disk), &tmp.join("b"), &Options::default()), Err(Error::Exists(_))));
    let _ = fs::remove_dir_all(tmp);
}

/// Writes an archive holding `manifest` and the given chunk entries.
fn archive(path: &Path, manifest: &[u8], chunks: &[(String, Vec<u8>)]) {
    let mut w = TarWriter::new(fs::File::create(path).expect("create"));
    w.entry(MANIFEST, manifest).expect("manifest");
    for (name, data) in chunks {
        w.entry(name, data).expect("chunk");
    }
    w.finish().expect("finish");
}

fn chunks_of(dir: &Path, m: &Manifest) -> Vec<(String, Vec<u8>)> {
    m.chunk_hashes().iter().map(|h| (chunk_name(h), fs::read(dir.join(chunk_name(h))).expect("chunk"))).collect()
}

#[test]
fn damaged_bundles_are_refused() {
    let tmp = scratch("verify");
    let (disk, _) = sample_disk(&tmp);
    let (m, _) = export(header(), &contents(&disk), &tmp.join("b"), &Options::default()).expect("export");
    let chunks = chunks_of(&tmp.join("b"), &m);
    let extract = |name: &str| {
        let dest = tmp.join(format!("out-{name}"));
        fs::create_dir_all(&dest).expect("dest");
        Reader::open(&tmp.join(name)).and_then(|r| r.extract(&dest))
    };

    // A chunk whose data isn't what its name says.
    let mut swapped = chunks.clone();
    swapped[0].1 = compress(b"not the chunk");
    archive(&tmp.join("bad-chunk.tar"), &m.to_json(), &swapped);
    assert!(matches!(extract("bad-chunk.tar"), Err(Error::ChunkHash(_))));

    // A disk whose chunks are fine but whose whole hash isn't.
    let mut wrong = m.clone();
    wrong.disks[0].blake3 = hash(b"else");
    archive(&tmp.join("bad-disk.tar"), &wrong.to_json(), &chunks);
    assert!(matches!(extract("bad-disk.tar"), Err(Error::Hash(p)) if p == "simee/userdata.img"));

    // A missing chunk, an extra one, one twice.
    archive(&tmp.join("missing.tar"), &m.to_json(), &chunks[1..]);
    assert!(matches!(extract("missing.tar"), Err(Error::Missing { count: 1, .. })));
    let mut extra = chunks.clone();
    extra.push((chunk_name(&hash(b"x")), compress(b"x")));
    archive(&tmp.join("extra.tar"), &m.to_json(), &extra);
    assert!(matches!(extract("extra.tar"), Err(Error::Tar(_))));
    let mut twice = chunks.clone();
    twice.push(chunks[0].clone());
    archive(&tmp.join("twice.tar"), &m.to_json(), &twice);
    assert!(matches!(extract("twice.tar"), Err(Error::Tar(_))));

    // Paths that would leave the destination.
    for path in ["../escape.img", "/etc/passwd", "simee/../../x", "./config.ini", "a//b", ""] {
        let mut evil = m.clone();
        evil.disks[0].path = path.into();
        archive(&tmp.join("evil.tar"), &evil.to_json(), &chunks);
        assert!(matches!(extract("evil.tar"), Err(Error::Path(p)) if p == path), "{path}");
    }
    assert!(!tmp.join("escape.img").exists() && !tmp.join("x").exists());
    // An archive whose entries aren't the bundle's.
    archive(&tmp.join("foreign.tar"), &m.to_json(), &[("../../x".into(), b"x".to_vec())]);
    assert!(matches!(extract("foreign.tar"), Err(Error::Tar(_))));

    // A newer major is refused as such, before the rest is read.
    let mut v: serde_json::Value = serde_json::from_slice(&m.to_json()).expect("json");
    v["format"] = 2.into();
    v["disks"] = "something format 2 means".into();
    archive(&tmp.join("v2.tar"), &serde_json::to_vec(&v).expect("json"), &chunks);
    assert!(matches!(extract("v2.tar"), Err(Error::Format(2))));
    assert!(Error::Format(2).to_string().contains("update simee"));
    // A huge manifest is refused by size, and a bulky field isn't built before `format` is read.
    let mut bulky: serde_json::Value = serde_json::from_slice(&m.to_json()).expect("json");
    bulky["format"] = 9.into();
    bulky["padding"] = serde_json::Value::Array(vec![0.into(); 100_000]);
    assert!(matches!(Manifest::parse(&serde_json::to_vec(&bulky).expect("json")), Err(Error::Format(9))));
    archive(&tmp.join("huge.tar"), &vec![b' '; MAX_MANIFEST as usize + 1], &chunks);
    assert!(matches!(Reader::open(&tmp.join("huge.tar")), Err(Error::Tar(_))));

    // A chunk that decompresses past chunk_size (its data is 2 MiB of zeros under a hash of
    // that) is refused, not decompressed into a larger buffer.
    let big = vec![0u8; 2 * CHUNK_SIZE as usize];
    let mut grown = m.clone();
    grown.disks[0].extents[0].hash = Some(hash(&big));
    let mut grown_chunks = chunks.clone();
    grown_chunks.push((chunk_name(&hash(&big)), compress(&big)));
    archive(&tmp.join("grown.tar"), &grown.to_json(), &grown_chunks);
    assert!(matches!(extract("grown.tar"), Err(Error::ChunkHash(h)) if h == hash(&big)));

    // A directory bundle whose manifest or chunk is a link is refused before it is read.
    #[cfg(unix)]
    {
        let linked = tmp.join("linked");
        fs::create_dir_all(linked.join("chunks")).expect("dir");
        std::os::unix::fs::symlink(tmp.join("b/manifest.json"), linked.join(MANIFEST)).expect("symlink");
        assert!(matches!(Reader::open(&linked), Err(Error::Unsupported(_))));
        fs::remove_file(linked.join(MANIFEST)).expect("rm");
        fs::copy(tmp.join("b/manifest.json"), linked.join(MANIFEST)).expect("copy");
        for h in m.chunk_hashes() {
            fs::create_dir_all(linked.join(chunk_name(h)).parent().expect("parent")).expect("dir");
            std::os::unix::fs::symlink("/dev/zero", linked.join(chunk_name(h))).expect("symlink");
        }
        assert!(matches!(extract("linked"), Err(Error::Unsupported(_))));
    }

    // A base delta (#171): `Reader::open`, which takes no base, refuses it before writing.
    let mut delta = m.clone();
    delta.disks[0].base = Some(Base { kind: "golden".into(), identity: "x".into(), blake3: hash(b"base"), size: 4 << 20 });
    delta.disks[0].extents[1] = Extent { offset: CHUNK_SIZE, len: CHUNK_SIZE, hash: None, zero: false, from_base: true };
    archive(&tmp.join("delta.tar"), &delta.to_json(), &chunks);
    assert!(matches!(Reader::open(&tmp.join("delta.tar")), Err(Error::Unsupported(_))));

    // Extents that don't tile the disk.
    let mut gap = m.clone();
    gap.disks[0].extents.remove(1);
    assert!(gap.validate().is_err());
    let mut two = m.clone();
    two.disks[0].extents[0].zero = true;
    assert!(two.validate().is_err(), "a hash and zero at once");
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn paths_and_hashes_are_checked_by_shape() {
    for ok in ["config.ini", "simee/userdata.img", "a.b/c-d_e", "\u{e9}t\u{e9}/stra\u{df}e"] {
        assert!(safe_path(ok), "{ok}");
    }
    // Ignorable and format code points: a zero-width space, joiner and no-break space, a bidi
    // override, a soft hyphen, a variation selector and a tag.
    let ignorables = ["a\u{200b}b", "a\u{200d}b", "\u{feff}a", "a\u{202e}b", "a\u{ad}b", "a\u{fe0f}", "a\u{e0041}"];
    for bad in ["", "/abs", "../x", "a/../b", "a/./b", ".", "a/", "a\\b", "a\0b"].into_iter().chain(ignorables) {
        assert!(!safe_path(bad), "{bad:?}");
    }
    assert!(safe_target("../a/b") && safe_target("/System/Library") && safe_target(&"a".repeat(crate::MAX_TARGET)));
    for bad in ["", "a\0b", "a\u{200b}"] {
        assert!(!safe_target(bad), "{bad:?}");
    }
    assert!(!safe_target(&"a".repeat(crate::MAX_TARGET + 1)), "longer than macOS makes");
    assert!(is_hash(&hash(b"x")));
    assert!(!is_hash(&hash(b"x").to_uppercase()) && !is_hash("abc"));
}

#[test]
fn windows_host_paths_are_checked_by_shape() {
    use crate::manifest::windows_host_path;
    assert!(windows_host_path("apks/base.apk") && windows_host_path("data.tar"));
    for bad in ["C:/x/y", "C:x", "a/C:x", "a:b", "a/b:c", "/abs", "../x", "a\\b"] {
        assert!(!windows_host_path(bad), "{bad:?}");
    }
    assert!(safe_path("a:b"), "an ordinary name off Windows");
}

#[cfg(not(unix))]
#[test]
fn a_destination_checks_every_path() {
    let tmp = std::env::temp_dir().join(format!("simee-bundle-hostpath-{}", std::process::id()));
    let (dest, outside) = (tmp.join("dest"), tmp.join("outside"));
    fs::create_dir_all(&dest).expect("dest");
    let root = crate::beneath::Beneath::new(&dest).expect("root");
    let absolute = outside.join("f").to_string_lossy().replace('\\', "/");
    for bad in [absolute.as_str(), "C:x", "a:b"] {
        assert!(matches!(root.create(bad), Err(Error::Path(_))), "{bad}");
        assert!(matches!(root.open(bad), Err(Error::Path(_))), "{bad}");
    }
    assert!(!outside.exists(), "nothing made beside the destination");
    let _ = fs::remove_dir_all(tmp);
}

fn hint() -> LinkHint {
    LinkHint {
        kind: "watch-phone".into(),
        role: "watch".into(),
        mechanism: Some("adb-forward".into()),
        peers: vec![PeerHint {
            platform: "android".into(),
            name: "Pixel 9".into(),
            role: "phone".into(),
            form_factor: Some("phone".into()),
            runtime: Some("system-images;android-36;google_apis;arm64-v8a".into()),
        }],
    }
}

#[test]
fn an_export_records_its_link_hints_and_a_reader_gets_them_back() {
    let tmp = scratch("hints");
    let (disk, _) = sample_disk(&tmp);
    let opts = Options { links: vec![hint()], ..Options::default() };
    let (m, _) = export(header(), &contents(&disk), &tmp.join("b.tar"), &opts).expect("export");
    assert_eq!(m.links, [hint()]);
    let r = Reader::open(&tmp.join("b.tar")).expect("open");
    assert_eq!(r.manifest().links, [hint()], "read back from the bundle");
    // Pin: a bundle with no links has no `links` key at all, as format 1 bundles before it.
    let (plain, _) = export(header(), &contents(&disk), &tmp.join("plain.tar"), &Options::default()).expect("export");
    assert!(plain.links.is_empty());
    assert!(!String::from_utf8_lossy(&plain.to_json()).contains("\"links\""));
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn link_hints_are_bounded_and_printable() {
    let mut m = header();
    m.chunk_size = CHUNK_SIZE;
    m.compression = COMPRESSION.into();
    m.links = vec![hint()];
    m.validate().expect("a plain hint");
    let mut long = hint();
    long.peers[0].name = "x".repeat(MAX_HINT_BYTES + 1);
    let mut control = hint();
    control.kind = "watch-phone\u{1b}[2J".into();
    let mut no_peer = hint();
    no_peer.peers.clear();
    for (what, bad) in
        [("long", vec![long]), ("control", vec![control]), ("no peer", vec![no_peer]), ("many", vec![hint(); MAX_LINK_HINTS + 1])]
    {
        m.links = bad;
        let e = m.validate().expect_err(what).to_string();
        assert!(e.contains("link hint"), "{what}: {e}");
    }
}

/// A chunk of data that is `seed`'s and no other chunk's.
fn patterned(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u32).wrapping_mul(2_654_435_761).wrapping_add(u32::from(seed) << 24).to_le_bytes()[3] ^ seed).collect()
}

/// Writes `chunks` (index, data) into a new file of `size` bytes, leaving the rest as holes.
fn sparse(path: &Path, size: u64, chunks: &[(u64, &[u8])]) -> Vec<u8> {
    sparse_at(path, size, CHUNK_SIZE, chunks)
}

/// `sparse` with chunks of `c` bytes.
fn sparse_at(path: &Path, size: u64, c: u64, chunks: &[(u64, &[u8])]) -> Vec<u8> {
    let f = fs::File::create(path).expect("create");
    f.set_len(size).expect("len");
    let mut bytes = vec![0u8; size as usize];
    for (i, data) in chunks {
        let at = i * c;
        f.write_all_at(data, at).expect("write");
        bytes[at as usize..at as usize + data.len()].copy_from_slice(data);
    }
    bytes
}

fn golden_base() -> Base {
    Base { kind: "avd-golden".into(), identity: "36_google_apis_arm64-v8a_0123456789ab".into(), blake3: String::new(), size: 0 }
}

#[test]
fn deltas_store_only_what_differs_from_the_base_and_extract_byte_identical() {
    let tmp = scratch("delta");
    let c = CHUNK_SIZE;
    let cs = c as usize;
    let chunk = |seed| patterned(seed, cs);
    // The base: data in chunks 0, 1, 2, 6 and 7; chunks 3 to 5 a hole.
    let base_path = tmp.join("golden-userdata.img");
    let base = sparse(&base_path, 8 * c, &[(0, &chunk(1)), (1, &chunk(2)), (2, &chunk(3)), (6, &chunk(4)), (7, &chunk(5))]);
    // The device: chunk 1 differs by a byte, chunk 3 has data where the base has a hole, chunk 6
    // was zeroed, and it is a chunk and a half longer than the base.
    let mut one = chunk(2);
    one[12345] ^= 1;
    let disk_path = tmp.join("userdata.img");
    let tail = patterned(9, cs + cs / 2);
    let data = sparse(
        &disk_path,
        9 * c + c / 2,
        &[(0, &chunk(1)), (1, &one), (2, &chunk(3)), (3, &chunk(6)), (6, &vec![0; cs]), (7, &chunk(5)), (8, &tail)],
    );
    let disks = |p: &Path| Contents { disks: vec![("simee/userdata.img".into(), p.to_path_buf())], ..contents(&disk_path) };
    let bases = [("simee/userdata.img".to_owned(), golden_base(), base_path.clone())];

    for to in ["d", "d.tar"] {
        let bundle = tmp.join(to);
        let (m, s) = header().export_against(&disks(&disk_path), &bases, &bundle, &Options::default()).expect("export");
        let d = &m.disks[0];
        let b = d.base.as_ref().expect("a delta");
        assert_eq!((b.kind.as_str(), b.blake3.as_str(), b.size), ("avd-golden", hash(&base).as_str(), 8 * c));
        assert_eq!(d.blake3, hash(&data));
        // base, changed, base, new, zeros (holes in both, then zeroed data), base, the tail.
        let kind = |e: &Extent| {
            if e.from_base {
                "base"
            } else if e.zero {
                "zero"
            } else {
                "chunk"
            }
        };
        let shape: Vec<(u64, u64, &str)> = d.extents.iter().map(|e| (e.offset / (c / 2), e.len / (c / 2), kind(e))).collect();
        assert_eq!(
            shape,
            [
                (0, 2, "base"),
                (2, 2, "chunk"),
                (4, 2, "base"),
                (6, 2, "chunk"),
                (8, 6, "zero"),
                (14, 2, "base"),
                (16, 2, "chunk"),
                (18, 1, "chunk")
            ]
        );
        assert_eq!(s.data_bytes, 3 * c + c / 2 + 12, "the changed, new and tail chunks, and config.ini");
        assert_eq!(s.zero_bytes, 3 * c);
        // Four distinct disk chunks and config.ini; nothing of the base.
        assert_eq!(s.unique_chunks, 5);

        // A reader that can't take a base refuses it, as before.
        assert!(matches!(Reader::open(&bundle), Err(Error::Unsupported(_))));
        // Missing or different bases are refused before anything is written.
        let out = tmp.join(format!("out-{to}"));
        fs::create_dir_all(&out).expect("out");
        let err = Reader::open_with_deltas(&bundle).expect("open").extract_with_bases(&out, &[]).expect_err("no base");
        assert!(matches!(&err, Error::Refused(e) if e.contains("no copy")), "{err}");
        let other = tmp.join("other.img");
        let mut changed = base.clone();
        changed[5 * cs] = 1;
        fs::write(&other, &changed).expect("other");
        let wrong = [("simee/userdata.img".to_owned(), other.clone())];
        let err = Reader::open_with_deltas(&bundle).expect("open").extract_with_bases(&out, &wrong).expect_err("wrong base");
        assert!(matches!(&err, Error::Refused(e) if e.contains("isn't that disk")), "{err}");
        fs::write(&other, &base[..cs]).expect("short");
        assert!(matches!(Reader::open_with_deltas(&bundle).expect("open").extract_with_bases(&out, &wrong), Err(Error::Refused(_))));
        assert_eq!(fs::read_dir(&out).expect("out").count(), 0, "nothing written");

        let given = [("simee/userdata.img".to_owned(), base_path.clone())];
        let r = Reader::open_with_deltas(&bundle).expect("open");
        assert_eq!(r.manifest(), &m);
        let x = r.extract_with_bases(&out, &given).expect("extract");
        assert_eq!(fs::read(out.join("simee/userdata.img")).expect("disk"), data, "byte-identical");
        assert_eq!(fs::read(out.join("config.ini")).expect("config"), b"AvdId=pixel\n");
        assert_eq!(x.written_bytes, s.data_bytes, "only the chunks count as written");
    }

    // A base that shares nothing with the disk isn't recorded: the bundle needs none.
    let unrelated = tmp.join("unrelated.img");
    sparse(&unrelated, 8 * c, &[(0, &chunk(7))]);
    let none = [("simee/userdata.img".to_owned(), golden_base(), unrelated)];
    let (m, _) = header().export_against(&disks(&disk_path), &none, &tmp.join("plain"), &Options::default()).expect("export");
    assert!(m.disks[0].base.is_none() && m.disks[0].extents.iter().all(|e| !e.from_base));
    Reader::open(&tmp.join("plain")).expect("a plain bundle");
    // With no bases it plans what `export` plans.
    let (with, _) = header().export_against(&contents(&disk_path), &[], &tmp.join("p2"), &Options::default()).expect("export");
    let (plain, _) = export(header(), &contents(&disk_path), &tmp.join("p3"), &Options::default()).expect("export");
    assert_eq!(with, plain);
    // A base for a disk the bundle doesn't have.
    let stray = [("simee/cache.img".to_owned(), golden_base(), base_path.clone())];
    assert!(header().export_against(&contents(&disk_path), &stray, &tmp.join("p4"), &Options::default()).is_err());
    assert!(!tmp.join("p4").exists());
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn a_bundle_is_the_same_on_any_number_of_threads() {
    let tmp = scratch("threads");
    let (disk, data) = sample_disk(&tmp);
    // Files of every size around a chunk's, as an iOS data directory holds, one of them empty.
    let mut contents = Contents { disks: vec![("a/disk.img".into(), disk)], files: vec![("b".into(), patterned(3, 5000))] };
    let mut want = vec![data];
    for (i, len) in [0, 1, 1024, 1025, CHUNK_SIZE as usize, CHUNK_SIZE as usize + 1, 3 * CHUNK_SIZE as usize].into_iter().enumerate() {
        let (file, bytes) = (tmp.join(format!("f{i}")), patterned(i as u8 + 20, len));
        fs::write(&file, &bytes).expect("file");
        contents.disks.push((format!("a/f{i}"), file));
        want.push(bytes);
    }
    let of = |threads: usize| {
        let to = tmp.join(format!("{threads}.tar"));
        let (m, _) = export(header(), &contents, &to, &Options { threads, ..Options::default() }).expect("export");
        for (d, want) in m.disks.iter().zip(&want) {
            assert_eq!(d.blake3, hash(want), "{} on {threads} threads", d.path);
        }
        fs::read(&to).expect("bundle")
    };
    let one = of(1);
    for threads in [2, 7, 16] {
        assert!(of(threads) == one, "{threads} threads write the bundle one does");
    }
    let out = tmp.join("out");
    fs::create_dir_all(&out).expect("out");
    Reader::open(&tmp.join("7.tar")).and_then(|r| r.extract(&out)).expect("extract");
    for ((path, _), want) in contents.disks.iter().zip(&want) {
        assert!(fs::read(out.join(path)).expect("disk") == *want, "{path}");
    }
    let _ = fs::remove_dir_all(tmp);
}

/// Times an export, an import and a hash of a file: `SIMEE_BENCH_DISK=<file> cargo test --release
/// -p simee-bundle bundle_costs -- --ignored --nocapture`.
#[test]
#[ignore = "a benchmark: needs SIMEE_BENCH_DISK, a disk image"]
fn bundle_costs() {
    let disk = PathBuf::from(std::env::var_os("SIMEE_BENCH_DISK").expect("SIMEE_BENCH_DISK"));
    let tmp = scratch("costs");
    let start = Instant::now();
    hash_file(&disk).expect("hash");
    let hashed = start.elapsed();
    let contents = Contents { disks: vec![("simee/userdata.img".into(), disk)], files: Vec::new() };
    let (tar, out) = (tmp.join("b.tar"), tmp.join("out"));
    let start = Instant::now();
    export(header(), &contents, &tar, &Options::default()).expect("export");
    let exported = start.elapsed();
    fs::create_dir_all(&out).expect("out");
    let start = Instant::now();
    Reader::open(&tar).and_then(|r| r.extract(&out)).expect("extract");
    println!("hash {hashed:.2?} export {exported:.2?} import {:.2?}", start.elapsed());
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn holes_are_zeros_found_without_reading() {
    let tmp = scratch("holes");
    // A small chunk keeps the file small; a multiple of 64 KiB so holes still show on 4 KiB blocks.
    let c: u64 = 64 << 10;
    let path = tmp.join("sparse.img");
    let written = [(1, 4096), (30, c as usize)];
    let bytes = sparse_at(&path, 40 * c, c, &[(1, &patterned(1, 4096)), (30, &patterned(2, c as usize))]);
    let f = fs::File::open(&path).expect("open");
    // Every written region is inside a reported data range (a file system may report more).
    if let Some(ranges) = crate::store::data_ranges(&f, 40 * c) {
        for (i, len) in written {
            let (s, e) = (i * c, i * c + len as u64);
            assert!(ranges.iter().any(|&(rs, re)| rs <= s && e <= re), "region {s}..{e} in {ranges:?}");
        }
    }
    let d =
        &crate::store::plan_disks(&[crate::store::ToPlan { path: "simee/userdata.img", file: &path, base: None }], c, 2).expect("plan")[0];
    let shape: Vec<(u64, u64, bool)> = d.extents.iter().map(|e| (e.offset / c, e.len / c, e.zero)).collect();
    assert_eq!(shape, [(0, 1, true), (1, 1, false), (2, 28, true), (30, 1, false), (31, 9, true)]);
    assert_eq!(d.blake3, hash(&bytes));

    let h = crate::store::Holes(Some(vec![(4096, 8192), (20_000, 30_000)]));
    assert!(h.is_hole(0, 4096));
    assert!(!h.is_hole(0, 4097));
    assert!(!h.is_hole(8191, 1));
    assert!(h.is_hole(8192, 11_808));
    assert!(!h.is_hole(8192, 11_809));
    assert!(h.is_hole(30_000, 1 << 20));
    let unknown = crate::store::Holes(None);
    assert!(!unknown.is_hole(0, 1), "a host that can't say reads everything");
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn bases_are_checked_by_shape() {
    let tmp = scratch("baseshape");
    let (disk, _) = sample_disk(&tmp);
    let (mut m, _) = export(header(), &contents(&disk), &tmp.join("b"), &Options::default()).expect("export");
    m.disks[0].base = Some(Base { blake3: hash(b"base"), size: 2 * CHUNK_SIZE, ..golden_base() });
    m.disks[0].extents[1] = Extent { offset: CHUNK_SIZE, len: CHUNK_SIZE, hash: None, zero: false, from_base: true };
    m.validate().expect("a delta");
    assert_eq!(m.stored_bytes(), CHUNK_SIZE + CHUNK_SIZE + 1000 + 12, "base ranges are written too");
    let mut short = m.clone();
    short.disks[0].base.as_mut().expect("base").size = CHUNK_SIZE;
    assert!(short.validate().expect_err("past the base").to_string().contains("ends past the base"));
    for (kind, identity) in [("", "x"), ("Golden", "x"), ("a/b", "x"), ("k", ""), ("k", "../x"), ("k", ".x"), ("k", "a/b"), ("k", "a b")] {
        let mut bad = m.clone();
        let b = bad.disks[0].base.as_mut().expect("base");
        (b.kind, b.identity) = (kind.into(), identity.into());
        assert!(bad.validate().is_err(), "{kind:?} {identity:?}");
    }
    let mut long = m.clone();
    long.disks[0].base.as_mut().expect("base").identity = "x".repeat(Base::MAX_IDENTITY + 1);
    assert!(long.validate().is_err());
    let _ = fs::remove_dir_all(tmp);
}
