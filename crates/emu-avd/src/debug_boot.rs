//! `emu -debug-boot`: one boot of a user-build image (a Play Store image) in which `adb root`
//! works, for setup a shell can't do (#424). Nothing in the image or the AVD changes; the next
//! boot without the flag is an ordinary user-build boot again.
//!
//! It is the mechanism Android's own `boot-debug.img` uses. A second ramdisk archive is appended
//! after the image's `ramdisk.img`, holding:
//! - `force_debuggable`, which tells first-stage init to load the two files below;
//! - `adb_debug.prop` ([`ADB_DEBUG_PROP`]): `ro.debuggable=1`, so `adb root` is allowed;
//! - `userdebug_plat_sepolicy.cil`: the platform SELinux policy of a userdebug build, which has
//!   the `su` domain a root adbd runs its shell in. A user image has no copy, so it is taken from
//!   the `google_apis` (userdebug) image of the same API level and ABI ([`userdebug_image`],
//!   [`plat_sepolicy`]).
//!
//! init honors `force_debuggable` only on an unlocked device, so the boot also tells the guest
//! `androidboot.verifiedbootstate=orange` ([`BOOTCONFIG`]). simee's normal boots, like the stock
//! emulator's, set no verified-boot state at all. SELinux stays enforcing.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use sim_core::hostfs::FileExt as _;

use crate::{Error, Result, parse_ini};

/// What the debug boot adds to the guest's bootconfig.
pub const BOOTCONFIG: [(&str, &str); 1] = [("androidboot.verifiedbootstate", "orange")];

/// AOSP's `adb_debug.prop`, which init loads with the highest priority when it honors
/// `force_debuggable`.
pub const ADB_DEBUG_PROP: &str = "ro.adb.secure=0\nro.debuggable=1\nro.force.debuggable=1\n";

/// Where the platform policy lives in a system partition: system-as-root images first.
const PLAT_SEPOLICY: [&str; 2] = ["/system/etc/selinux/plat_sepolicy.cil", "/etc/selinux/plat_sepolicy.cil"];

/// Image tags whose builds are userdebug, in the order they're looked for.
const USERDEBUG_TAGS: [&str; 2] = ["google_apis", "default"];

/// The legacy LZ4 frame the kernel unpacks ramdisks from (`lz4 -l`), as the image's own ramdisk.
const LZ4_LEGACY_MAGIC: u32 = 0x184C_2102;
/// The legacy frame's chunk: 8 MiB of input each.
const LZ4_LEGACY_CHUNK: usize = 8 << 20;

fn build_props(sysdir: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(sysdir.join("build.prop")).map(|t| parse_ini(&t)).unwrap_or_default()
}

/// The image the userdebug policy comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub sysdir: PathBuf,
    /// Its `ro.build.id`, and the booted image's, which may differ (a Play image and its
    /// `google_apis` sibling are often a build apart).
    pub build_id: String,
    pub target_build_id: String,
}

/// The userdebug image matching the user image in `sysdir`: the same API level
/// (`ro.build.version.sdk`) and ABI, from `system-images/<api>/<tag>/<abi>` beside it, tag
/// `google_apis` first. An error says why there is none, and how to get it.
pub fn userdebug_image(sysdir: &Path) -> Result<Source> {
    let target = build_props(sysdir);
    let get = |p: &BTreeMap<String, String>, k: &str| p.get(k).cloned().unwrap_or_default();
    let build_type = get(&target, "ro.build.type");
    if build_type.is_empty() {
        return Err(Error::Config(format!("-debug-boot: {} has no build.prop with ro.build.type", sysdir.display())));
    }
    if build_type != "user" {
        return Err(Error::Config(format!(
            "-debug-boot: {} is already a {build_type} build: `adb root` works on it without -debug-boot",
            sysdir.display()
        )));
    }
    let sdk = get(&target, "ro.build.version.sdk");
    let abi = sysdir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let api_dir = sysdir.parent().and_then(Path::parent);
    let mut seen = Vec::new();
    for tag in USERDEBUG_TAGS {
        let Some(dir) = api_dir.map(|d| d.join(tag).join(&abi)) else { continue };
        if dir == sysdir || !dir.join("system.img").is_file() {
            continue;
        }
        let props = build_props(&dir);
        let (ty, their_sdk) = (get(&props, "ro.build.type"), get(&props, "ro.build.version.sdk"));
        if ty == "userdebug" && their_sdk == sdk {
            return Ok(Source { sysdir: dir, build_id: get(&props, "ro.build.id"), target_build_id: get(&target, "ro.build.id") });
        }
        seen.push(format!("{} ({ty} build, SDK {their_sdk})", dir.display()));
    }
    let api = api_dir.and_then(Path::file_name).map(|n| n.to_string_lossy().trim_start_matches("android-").to_owned()).unwrap_or_default();
    let found = if seen.is_empty() { String::new() } else { format!("; found only {}", seen.join(", ")) };
    Err(Error::Config(format!(
        "-debug-boot needs the userdebug google_apis image of the same API level (SDK {sdk}, {abi}) for its SELinux policy, \
         and there is none beside {}{found}. Get it with: emu -provision {api} -tag google_apis -abi {abi}",
        sysdir.display()
    )))
}

/// The SDK levels whose user-build adbd takes no key property (#2295): their only key sources are
/// `/adb_keys` on the verity-checked system partition and [`ADB_KEYS`] in metadata-encrypted user
/// data, so the host's key can't go in at boot the way API 31's `qemu.adb.pubkey` does.
pub const KEYLESS_SDKS: std::ops::RangeInclusive<u32> = 29..=30;

/// Where adbd reads the keys a user authorized.
pub const ADB_KEYS: &str = "/data/misc/adb/adb_keys";

/// What a boot does about the host's adb key on a user image of [`KEYLESS_SDKS`] (#2295).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstBootKey {
    /// Nothing: not a first boot, not a user build, or a level whose adbd reads the key from
    /// bootconfig (`androidboot.qemu.adb.pubkey`).
    NotNeeded,
    /// Debug-boot this first boot with `source`'s policy, push the host's key to [`ADB_KEYS`] as
    /// root, then reboot normally.
    Authorize(Source),
    /// The image's userdebug sibling isn't installed: the boot goes on unauthorized, and the
    /// message says so and how to get the sibling. The next first boot tries again.
    NoUserdebug(String),
}

/// The marker in `<avd>/simee/` that a first boot's authorization hasn't finished: written before
/// the first boot creates user data, removed only once [`ADB_KEYS`] is read back holding the key.
/// A start that finds it (emu died in the debug boot or the push) is still a first boot for
/// [`first_boot_key`], so it debug-boots and authorizes again.
pub const AUTHORIZE_PENDING: &str = "authorize-pending";

/// Whether the AVD whose simee state is `state_dir` still owes its first boot's authorization
/// ([`AUTHORIZE_PENDING`]).
pub fn authorize_pending(state_dir: &Path) -> bool {
    state_dir.join(AUTHORIZE_PENDING).exists()
}

/// The policy for the image in `sysdir` on a boot that is a `first_boot` (no user data yet, or
/// [`authorize_pending`]): a user build at an SDK in [`KEYLESS_SDKS`] needs its key authorized
/// from a debug boot.
pub fn first_boot_key(sysdir: &Path, first_boot: bool) -> FirstBootKey {
    if !first_boot {
        return FirstBootKey::NotNeeded;
    }
    let props = build_props(sysdir);
    let get = |k: &str| props.get(k).map(String::as_str).unwrap_or_default();
    let sdk = get("ro.build.version.sdk").parse::<u32>().ok();
    if get("ro.build.type") != "user" || !sdk.is_some_and(|s| KEYLESS_SDKS.contains(&s)) {
        return FirstBootKey::NotNeeded;
    }
    match userdebug_image(sysdir) {
        Ok(source) => FirstBootKey::Authorize(source),
        Err(e) => FirstBootKey::NoUserdebug(format!(
            "this first boot can't authorize the host's adb key (SDK {} user images read it only from {ADB_KEYS}, \
             written from a debug boot): {}. It boots unauthorized (`adb devices` says unauthorized); the next first \
             boot (a new AVD, or -wipe-data) tries again",
            sdk.unwrap_or_default(),
            e
        )),
    }
}

/// Where the host's adb public key comes from for [`FirstBootKey::Authorize`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKey {
    /// `adbkey.pub`'s line, as adb wrote it.
    Public(String),
    /// No usable `adbkey.pub` in the directory: load `adbkey` (or make the pair, as adb does on
    /// first use) and take its public line.
    Make,
}

/// The host key in adb's directory `android_dir` (`~/.android`).
pub fn host_key(android_dir: &Path) -> HostKey {
    match std::fs::read_to_string(android_dir.join("adbkey.pub")) {
        Ok(text) if !text.trim().is_empty() => HostKey::Public(text.trim().to_owned()),
        _ => HostKey::Make,
    }
}

/// A GPT partition's name, byte offset and length.
pub type GptPartition = (String, u64, u64);

/// The name, byte offset and length of each partition in a GPT disk's first sectors (`head`
/// holds at least the header and its table), or None when it isn't GPT. An entry whose sectors
/// overflow a byte offset is an error.
pub fn gpt_partitions(head: &[u8]) -> std::result::Result<Option<Vec<GptPartition>>, String> {
    let Some(h) = head.get(512..512 + 92) else { return Ok(None) };
    if &h[..8] != b"EFI PART" {
        return Ok(None);
    }
    gpt_entries(h, head).transpose()
}

/// The partitions of a GPT header `h` in `head`: None when its table isn't readable (not GPT
/// after all), Some(Err) when an entry overflows.
fn gpt_entries(h: &[u8], head: &[u8]) -> Option<std::result::Result<Vec<GptPartition>, String>> {
    let lba = u64::from_le_bytes(h[72..80].try_into().ok()?);
    let (count, size) = (u32::from_le_bytes(h[80..84].try_into().ok()?) as usize, u32::from_le_bytes(h[84..88].try_into().ok()?) as usize);
    if size < 128 || count > 1024 {
        return None;
    }
    let table = head.get(usize::try_from(lba.checked_mul(512)?).ok()?..)?;
    let mut out = Vec::new();
    for e in table.chunks_exact(size).take(count) {
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let (first, last) = (u64::from_le_bytes(e[32..40].try_into().ok()?), u64::from_le_bytes(e[40..48].try_into().ok()?));
        let name: Vec<u16> = e[56..128].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
        let name = String::from_utf16_lossy(&name);
        let bytes = first.checked_mul(512).zip(last.checked_sub(first)?.checked_add(1).and_then(|n| n.checked_mul(512)));
        let Some((off, len)) = bytes else {
            return Some(Err(format!("GPT partition {name}'s sectors {first}..={last} overflow a byte offset")));
        };
        out.push((name, off, len));
    }
    Some(Ok(out))
}

/// A logical partition's name and its extents, (byte offset within super, length) each.
pub type LogicalPartition = (String, Vec<(u64, u64)>);

/// The logical partitions in a super partition's metadata, read from `meta`: the super
/// partition's first bytes, through its primary metadata slot (`LP_PARTITION_RESERVED_BYTES`
/// 4096, then the geometry and its backup, 4096 each, then slot 0). Each partition has its
/// linear extents as (byte offset within super, length).
pub fn lp_partitions(meta: &[u8]) -> std::result::Result<Vec<LogicalPartition>, String> {
    let u32_at = |b: &[u8], at: usize| b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().expect("4 bytes")));
    let u64_at = |b: &[u8], at: usize| b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().expect("8 bytes")));
    let geo = meta.get(4096..8192).ok_or("too short for the super partition's geometry")?;
    if u32_at(geo, 0) != Some(0x616C_4467) {
        return Err("no logical partition geometry (magic 0x616c4467)".into());
    }
    let header = meta.get(4096 * 3..).ok_or("too short for the metadata")?;
    if u32_at(header, 0) != Some(0x414C_5030) {
        return Err("no logical partition metadata header (magic 0x414c5030)".into());
    }
    let header_size = u32_at(header, 8).ok_or("short header")? as usize;
    let body = header.get(header_size..).ok_or("short metadata")?;
    // Four table descriptors (offset, entries, entry size) after the two checksums.
    let table = |n: usize| -> Option<(usize, usize, usize)> {
        let at = 80 + n * 12;
        Some((u32_at(header, at)? as usize, u32_at(header, at + 4)? as usize, u32_at(header, at + 8)? as usize))
    };
    let ((po, pn, pe), (eo, en, ee)) = (table(0).ok_or("short header")?, table(1).ok_or("short header")?);
    if pe < 52 || ee < 24 {
        return Err("metadata tables are too small".into());
    }
    let extent = |i: usize| -> Option<(u64, u32, u64, u32)> {
        let e = body.get(eo + i * ee..eo + (i + 1) * ee)?;
        Some((u64_at(e, 0)?, u32_at(e, 8)?, u64_at(e, 12)?, u32_at(e, 20)?))
    };
    let mut out = Vec::new();
    for i in 0..pn {
        let p = body.get(po + i * pe..po + (i + 1) * pe).ok_or("partition table runs past the metadata")?;
        let name = String::from_utf8_lossy(&p[..36]).trim_end_matches('\0').to_owned();
        let (first, count) = (u32_at(p, 40).unwrap_or(0) as usize, u32_at(p, 44).unwrap_or(0) as usize);
        let mut runs = Vec::new();
        for x in first..first + count {
            if x >= en {
                return Err(format!("{name}: extent {x} is past the table's {en}"));
            }
            let (sectors, kind, data, source) = extent(x).ok_or("extent table runs past the metadata")?;
            // Linear on the super device itself; a zero extent or another device isn't readable here.
            if kind != 0 || source != 0 {
                return Err(format!("{name}: extent {x} is not a linear extent on super"));
            }
            let bytes = data.checked_mul(512).zip(sectors.checked_mul(512));
            runs.push(bytes.ok_or_else(|| format!("{name}: extent {x} at sector {data} ({sectors} sectors) overflows a byte offset"))?);
        }
        out.push((name, runs));
    }
    Ok(out)
}

/// Where the `system` filesystem is in a system image: (byte offset, length). The image is a
/// GPT disk holding a `super` partition (dynamic partitions), a GPT disk with a `system`
/// partition, or the filesystem itself.
pub fn system_partition(file: &File) -> std::result::Result<(u64, u64), String> {
    partition(file, "system", true)
}

/// What [`partition`] says of a disk with no GPT, and of a partition in several pieces: layouts it
/// can't read, as against an image that lacks the partition.
pub(crate) const NOT_GPT: &str = "isn't a GPT disk";
pub(crate) const PIECES: &str = "pieces";

/// Where partition `name` (or `name_a`) is in a system image: (byte offset, length), a GPT
/// partition of that name or a logical one in its `super`. `whole` takes a disk that isn't GPT
/// as the partition itself.
pub fn partition(file: &File, name: &str, whole: bool) -> std::result::Result<(u64, u64), String> {
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let read = |off: u64, n: usize| -> std::result::Result<Vec<u8>, String> {
        let mut b = vec![0u8; n.min(len.saturating_sub(off) as usize)];
        file.read_exact_at(&mut b, off).map_err(|e| e.to_string())?;
        Ok(b)
    };
    let head = read(0, 64 << 10)?;
    let Some(parts) = gpt_partitions(&head)? else {
        return if whole { Ok((0, len)) } else { Err(format!("the image {NOT_GPT}: no {name} partition")) };
    };
    let named = |want: &str| parts.iter().find(|(n, _, _)| n == want || n.strip_suffix("_a") == Some(want)).cloned();
    if let Some((_, off, size)) = named(name) {
        return Ok((off, size));
    }
    let (_, super_off, _) = named("super").ok_or_else(|| {
        format!("no super or {name} partition (partitions: {})", parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", "))
    })?;
    // The geometry says how big a metadata slot is; read through the primary one.
    let geo_off = super_off.checked_add(4096).ok_or_else(|| format!("super at byte {super_off} overflows"))?;
    let geo = read(geo_off, 4096)?;
    let max = geo.get(40..44).map_or(65536, |s| u32::from_le_bytes(s.try_into().expect("4 bytes"))) as usize;
    let meta = read(super_off, 4096 * 3 + max.min(1 << 20))?;
    let logical = lp_partitions(&meta)?;
    let (_, runs) = logical.iter().find(|(n, _)| n == name || n.strip_suffix("_a") == Some(name)).ok_or_else(|| {
        format!("no {name} partition in super (has {})", logical.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", "))
    })?;
    match runs.as_slice() {
        [(off, size)] => Ok((super_off.checked_add(*off).ok_or_else(|| format!("{name} at byte {off} in super overflows"))?, *size)),
        _ => Err(format!("the {name} partition is in {} {PIECES}; one is read", runs.len())),
    }
}

/// The platform SELinux policy (`plat_sepolicy.cil`) in the system image `system_img`.
pub fn plat_sepolicy(system_img: &Path) -> Result<Vec<u8>> {
    system_file(system_img, &PLAT_SEPOLICY)
}

/// The userdebug image's `sqlite3` (Play images have none), which the account-free Wear setup
/// runs on a Play phone during its debug boot. It links only against libraries every image of
/// that API level has.
pub const SQLITE3: &str = "/system/bin/sqlite3";

/// The first of `paths` that the `system` partition of `system_img` has.
pub fn system_file(system_img: &Path, paths: &[&str]) -> Result<Vec<u8>> {
    let what = |e: String| Error::Config(format!("reading {} from {}: {e}", paths.join(" or "), system_img.display()));
    let file = File::open(system_img).map_err(|e| Error::Io(system_img.to_path_buf(), e))?;
    let (off, len) = system_partition(&file).map_err(what)?;
    let fs = emu_ext4::read::Reader::open(&file, off, len).map_err(|e| what(format!("the system partition: {e}")))?;
    let mut last = String::from("no paths");
    for path in paths {
        match fs.read(path) {
            Ok(data) => return Ok(data),
            Err(e) => last = e.to_string(),
        }
    }
    Err(what(last))
}

/// The uncompressed archive of the debug ramdisk's three files, then the trailer.
pub fn debug_cpio(cil: &[u8]) -> Vec<u8> {
    sim_core::initramfs::archive(&[
        ("force_debuggable", &[]),
        ("adb_debug.prop", ADB_DEBUG_PROP.as_bytes()),
        ("userdebug_plat_sepolicy.cil", cil),
    ])
}

/// `data` in the legacy LZ4 frame the image's own `ramdisk.img` uses, so the kernel unpacks it
/// as the next archive after the image's.
pub fn lz4_legacy(data: &[u8]) -> Vec<u8> {
    let mut out = LZ4_LEGACY_MAGIC.to_le_bytes().to_vec();
    for chunk in data.chunks(LZ4_LEGACY_CHUNK) {
        let mut block = vec![0u8; lz4_flex::block::get_maximum_output_size(chunk.len())];
        // The buffer is the bound for this input, so compressing into it can't run out of room.
        let n = lz4_flex::block::compress_into(chunk, &mut block).expect("a buffer of the maximum output size");
        out.extend_from_slice(&(n as u32).to_le_bytes());
        out.extend_from_slice(&block[..n]);
    }
    out
}

/// `framed` (a ramdisk in the legacy LZ4 frame, as [`lz4_legacy`] writes it and the SDK's images
/// ship it) unpacked. Frames may follow one another; zero padding after the last is ignored.
pub fn unlz4_legacy(framed: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let word = |at: usize| framed.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")));
    if word(0) != Some(LZ4_LEGACY_MAGIC) {
        return Err("not in the legacy LZ4 frame (magic 0x184c2102)".into());
    }
    let (mut out, mut at) = (Vec::new(), 4usize);
    let mut chunk = vec![0u8; LZ4_LEGACY_CHUNK];
    while let Some(n) = word(at) {
        at += 4;
        match n {
            LZ4_LEGACY_MAGIC => continue,
            0 => break,
            n => {
                let block =
                    framed.get(at..at + n as usize).ok_or_else(|| format!("an LZ4 block of {n} bytes runs past the end at byte {at}"))?;
                let len = lz4_flex::block::decompress_into(block, &mut chunk).map_err(|e| format!("an LZ4 block at byte {at}: {e}"))?;
                out.extend_from_slice(&chunk[..len]);
                at += n as usize;
            }
        }
    }
    Ok(out)
}

/// What a debug boot appends after the image's ramdisk: `source`'s policy, archived and framed.
pub fn archive(source: &Source) -> Result<Vec<u8>> {
    Ok(lz4_legacy(&debug_cpio(&plat_sepolicy(&source.sysdir.join("system.img"))?)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testing::{gpt, lp};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-avd-debug-boot-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    fn image(sdk: &Path, tag: &str, build_type: &str, api: u32, id: &str) -> PathBuf {
        let dir = sdk.join("system-images/android-36").join(tag).join("arm64-v8a");
        std::fs::create_dir_all(&dir).expect("image dir");
        std::fs::write(dir.join("build.prop"), format!("ro.build.type={build_type}\nro.build.version.sdk={api}\nro.build.id={id}\n"))
            .expect("props");
        std::fs::write(dir.join("system.img"), b"").expect("system");
        dir
    }

    /// An image at `system-images/android-<api>/<tag>/arm64-v8a` with only a `build.prop`.
    fn image_at(sdk: &Path, api: u32, tag: &str, build_type: &str) -> PathBuf {
        let dir = sdk.join(format!("system-images/android-{api}")).join(tag).join("arm64-v8a");
        std::fs::create_dir_all(&dir).expect("image dir");
        std::fs::write(dir.join("build.prop"), format!("ro.build.type={build_type}\nro.build.version.sdk={api}\nro.build.id=X\n"))
            .expect("props");
        std::fs::write(dir.join("system.img"), b"").expect("system");
        dir
    }

    #[test]
    fn a_first_boot_of_an_api_29_or_30_user_image_authorizes_from_its_userdebug_sibling() {
        let sdk = scratch("authorize");
        for api in [29, 30] {
            let play = image_at(&sdk, api, "google_apis_playstore", "user");
            let apis = image_at(&sdk, api, "google_apis", "userdebug");
            match first_boot_key(&play, true) {
                FirstBootKey::Authorize(s) => assert_eq!(s.sysdir, apis),
                other => panic!("API {api}: {other:?}"),
            }
            // Only a first boot: user data that exists already holds whatever adbd was given.
            assert_eq!(first_boot_key(&play, false), FirstBootKey::NotNeeded);
        }
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn a_missing_sibling_warns_with_the_provision_command_and_boots_unauthorized() {
        let sdk = scratch("authorize-missing");
        let play = image_at(&sdk, 30, "google_apis_playstore", "user");
        let FirstBootKey::NoUserdebug(why) = first_boot_key(&play, true) else { panic!("no sibling") };
        assert!(why.contains("emu -provision 30 -tag google_apis -abi arm64-v8a"), "{why}");
        assert!(why.contains("boots unauthorized") && why.contains("next first boot"), "{why}");
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn other_levels_and_userdebug_images_need_no_authorization() {
        let sdk = scratch("authorize-not");
        // API 31 and newer read the key from bootconfig; API 28 and older aren't booted.
        for api in [28, 31, 36] {
            let play = image_at(&sdk, api, "google_apis_playstore", "user");
            image_at(&sdk, api, "google_apis", "userdebug");
            assert_eq!(first_boot_key(&play, true), FirstBootKey::NotNeeded, "API {api}");
        }
        // A userdebug image doesn't check keys at all.
        let apis = image_at(&sdk, 30, "google_apis", "userdebug");
        assert_eq!(first_boot_key(&apis, true), FirstBootKey::NotNeeded);
        // No build.prop: nothing is known, so nothing is done.
        assert_eq!(first_boot_key(&sdk.join("nowhere"), true), FirstBootKey::NotNeeded);
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn the_host_key_is_adbkey_pub_else_made_as_adb_makes_it() {
        let dir = scratch("host-key");
        assert_eq!(host_key(&dir), HostKey::Make, "no adbkey.pub");
        std::fs::write(dir.join("adbkey.pub"), " \n").expect("blank");
        assert_eq!(host_key(&dir), HostKey::Make, "a blank one isn't a key");
        std::fs::write(dir.join("adbkey.pub"), "QAAAAB== user@host\n").expect("pub");
        assert_eq!(host_key(&dir), HostKey::Public("QAAAAB== user@host".into()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_play_image_takes_its_google_apis_sibling() {
        let sdk = scratch("match");
        let play = image(&sdk, "google_apis_playstore", "user", 36, "BE2A.250530.026.D1");
        let apis = image(&sdk, "google_apis", "userdebug", 36, "BE2A.250530.026.F3");
        let got = userdebug_image(&play).expect("match");
        assert_eq!(got, Source { sysdir: apis, build_id: "BE2A.250530.026.F3".into(), target_build_id: "BE2A.250530.026.D1".into() });
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn the_default_aosp_image_is_the_fallback() {
        let sdk = scratch("default");
        let play = image(&sdk, "google_apis_playstore", "user", 36, "A");
        let aosp = image(&sdk, "default", "userdebug", 36, "B");
        assert_eq!(userdebug_image(&play).expect("match").sysdir, aosp);
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn no_matching_image_is_refused_with_how_to_get_one() {
        let sdk = scratch("none");
        let play = image(&sdk, "google_apis_playstore", "user", 36, "A");
        let err = userdebug_image(&play).expect_err("nothing beside it").to_string();
        assert!(err.contains("emu -provision 36 -tag google_apis -abi arm64-v8a"), "{err}");
        // A sibling of another API level, or a user build, doesn't match; the error says what it saw.
        image(&sdk, "google_apis", "userdebug", 35, "B");
        let err = userdebug_image(&play).expect_err("other API").to_string();
        assert!(err.contains("found only") && err.contains("SDK 35"), "{err}");
        image(&sdk, "google_apis", "user", 36, "B");
        assert!(userdebug_image(&play).expect_err("user build").to_string().contains("user build"));
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn a_userdebug_image_needs_no_debug_boot_and_an_unknown_one_is_refused() {
        let sdk = scratch("already");
        let apis = image(&sdk, "google_apis", "userdebug", 36, "B");
        assert!(userdebug_image(&apis).expect_err("already").to_string().contains("works on it without -debug-boot"));
        let bare = sdk.join("bare");
        std::fs::create_dir_all(&bare).expect("bare");
        assert!(userdebug_image(&bare).expect_err("no build.prop").to_string().contains("no build.prop"));
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn the_archive_holds_the_three_files_init_looks_for_in_newc_order() {
        let cpio = debug_cpio(b"(type su)\n");
        let mut names = Vec::new();
        let mut at = 0;
        while at < cpio.len() {
            assert_eq!(&cpio[at..at + 6], b"070701", "entry at {at}");
            let field =
                |n: usize| u32::from_str_radix(std::str::from_utf8(&cpio[at + 6 + n * 8..at + 14 + n * 8]).expect("hex"), 16).expect("hex");
            let (size, name_len) = (field(6) as usize, field(11) as usize);
            let name = std::str::from_utf8(&cpio[at + 110..at + 110 + name_len - 1]).expect("name").to_owned();
            let data_at = (at + 110 + name_len).next_multiple_of(4);
            let data = &cpio[data_at..data_at + size];
            match name.as_str() {
                "adb_debug.prop" => assert!(std::str::from_utf8(data).expect("prop").contains("ro.debuggable=1\n")),
                "userdebug_plat_sepolicy.cil" => assert_eq!(data, b"(type su)\n"),
                _ => assert!(data.is_empty()),
            }
            names.push(name);
            at = (data_at + size).next_multiple_of(4);
        }
        assert_eq!(names, ["force_debuggable", "adb_debug.prop", "userdebug_plat_sepolicy.cil", "TRAILER!!!"]);
        assert_eq!(cpio.len() % 4, 0);
    }

    #[test]
    fn the_legacy_lz4_frame_round_trips_in_8_mib_chunks() {
        let data: Vec<u8> = (0..(9 << 20)).map(|i: u32| (i % 251) as u8 ^ (i >> 13) as u8).collect();
        let framed = lz4_legacy(&data);
        assert_eq!(&framed[..4], &[0x02, 0x21, 0x4C, 0x18]);
        let (mut at, mut out) = (4, Vec::new());
        while at < framed.len() {
            let n = u32::from_le_bytes(framed[at..at + 4].try_into().expect("size")) as usize;
            let mut chunk = vec![0u8; LZ4_LEGACY_CHUNK];
            let len = lz4_flex::block::decompress_into(&framed[at + 4..at + 4 + n], &mut chunk).expect("block");
            out.extend_from_slice(&chunk[..len]);
            at += 4 + n;
        }
        assert_eq!(out, data);
        assert_eq!(unlz4_legacy(&framed).expect("unpacks"), data);
    }

    /// The SDK's ramdisks are one frame; the kernel also takes frames one after another, and the
    /// zero padding an image may end with.
    #[test]
    fn unpacking_follows_frames_and_stops_at_padding() {
        let mut two = lz4_legacy(b"first ");
        two.extend_from_slice(&lz4_legacy(b"second"));
        two.extend_from_slice(&[0; 12]);
        assert_eq!(unlz4_legacy(&two).expect("unpacks"), b"first second");
        assert!(unlz4_legacy(b"\x1f\x8b\x08\x00").expect_err("gzip").contains("legacy LZ4"));
        let mut cut = lz4_legacy(b"some bytes to compress");
        cut.truncate(cut.len() - 3);
        assert!(unlz4_legacy(&cut).expect_err("cut").contains("runs past"));
    }

    #[test]
    fn gpt_and_super_metadata_name_their_partitions() {
        let disk = gpt(64, &[("vbmeta", 34, 2), ("super", 40, 24)]);
        assert_eq!(gpt_partitions(&disk), Ok(Some(vec![("vbmeta".into(), 34 * 512, 1024), ("super".into(), 40 * 512, 24 * 512)])));
        assert_eq!(gpt_partitions(&vec![0u8; 4096]), Ok(None), "not GPT");
        let meta = lp(&[("system", &[(2048, 100)]), ("vendor", &[(4096, 8), (8192, 8)])]);
        let parts = lp_partitions(&meta).expect("metadata");
        assert_eq!(
            parts,
            vec![("system".into(), vec![(2048 * 512, 100 * 512)]), ("vendor".into(), vec![(4096 * 512, 4096), (8192 * 512, 4096)])]
        );
        assert!(lp_partitions(&meta[..4096]).is_err(), "truncated");
        let mut bad = meta.clone();
        bad[4096 * 3] ^= 1;
        assert!(lp_partitions(&bad).expect_err("bad magic").contains("header"));
    }

    #[test]
    fn sector_numbers_that_overflow_a_byte_offset_are_errors() {
        // A GPT entry whose first sector, or whose length, is past u64 in bytes.
        let disk = gpt(64, &[("super", u64::MAX / 256, 2)]);
        assert!(gpt_partitions(&disk).expect_err("first").contains("overflow"));
        let disk = gpt(64, &[("super", 0, u64::MAX / 256)]);
        assert!(gpt_partitions(&disk).expect_err("length").contains("overflow"));
        // A logical extent whose sector or sector count is past u64 in bytes.
        let meta = lp(&[("system", &[(u64::MAX / 256, 1)])]);
        assert!(lp_partitions(&meta).expect_err("sector").contains("overflows"));
        let meta = lp(&[("system", &[(0, u64::MAX / 256)])]);
        assert!(lp_partitions(&meta).expect_err("count").contains("overflows"));
        // super's GPT offset near u64::MAX: its geometry's offset overflows.
        let dir = scratch("overflow");
        let mut disk = gpt(64, &[("super", (u64::MAX - 100) / 512, 1)]);
        disk.truncate(64 * 512);
        let img = dir.join("system.img");
        std::fs::write(&img, &disk).expect("disk");
        let err = system_partition(&File::open(&img).expect("open")).expect_err("super offset");
        assert!(err.contains("overflows"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_system_policy_is_read_out_of_super_in_a_gpt_disk() {
        let dir = scratch("disk");
        // An ext4 filesystem (the formatter's: a root with lost+found) placed as super's system.
        let fs_path = dir.join("fs.img");
        let fs = File::options().read(true).write(true).create(true).truncate(true).open(&fs_path).expect("fs");
        emu_ext4::format(&fs, emu_ext4::MIN_SIZE, "system", [1; 16]).expect("format");
        let fs_bytes = std::fs::read(&fs_path).expect("fs bytes");
        let (super_lba, sys_sector) = (2048u64, 2048u64);
        let sectors = super_lba + sys_sector + fs_bytes.len() as u64 / 512;
        let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
        let meta = lp(&[("system", &[(sys_sector, fs_bytes.len() as u64 / 512)])]);
        let s = (super_lba * 512) as usize;
        disk[s..s + meta.len()].copy_from_slice(&meta);
        let at = s + (sys_sector * 512) as usize;
        disk[at..at + fs_bytes.len()].copy_from_slice(&fs_bytes);
        let img = dir.join("system.img");
        std::fs::write(&img, &disk).expect("disk");
        let file = File::open(&img).expect("open");
        assert_eq!(system_partition(&file), Ok((at as u64, fs_bytes.len() as u64)));
        let reader = emu_ext4::read::Reader::open(&file, at as u64, fs_bytes.len() as u64).expect("ext4");
        assert_eq!(reader.list("/").expect("root"), vec!["lost+found"]);
        // No policy in it: the error names the file.
        let err = plat_sepolicy(&img).expect_err("no cil").to_string();
        assert!(err.contains("plat_sepolicy.cil") && err.contains("system.img"), "{err}");
        // A bare filesystem image is read whole.
        assert_eq!(system_partition(&fs), Ok((0, fs_bytes.len() as u64)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The SDK's android-36 google_apis image, when this host has it: the real policy.
    #[test]
    #[ignore = "needs the SDK's system-images/android-36/google_apis/arm64-v8a"]
    fn the_sdk_google_apis_image_has_a_userdebug_policy() {
        let sdk = crate::Env::from_env().sdk_or_default();
        let cil = plat_sepolicy(&sdk.join("system-images/android-36/google_apis/arm64-v8a/system.img")).expect("policy");
        let text = String::from_utf8_lossy(&cil);
        assert!(text.contains("(type su)"), "a userdebug policy has the su domain ({} bytes)", cil.len());
        let sqlite = system_file(&sdk.join("system-images/android-36/google_apis/arm64-v8a/system.img"), &[SQLITE3]).expect("sqlite3");
        assert_eq!(&sqlite[..4], b"\x7fELF");
    }
}
