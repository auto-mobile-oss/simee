//! The CAs an AVD's system image trusts on emu (#713): HTTPS inspection without root (a Play Store
//! image) and across guest reboots.
//!
//! simee **declares** a CA by leaving its certificate in `<avd>/simee/system-ca/<sha256>.pem`
//! ([`declare`]), and takes it back by removing that file ([`withdraw`]). Nothing else changes on
//! disk: not the SDK's image, not the stock emulator's files in the AVD directory.
//!
//! At every boot (a guest reboot included: emu plans its disks again) emu reads the declarations
//! ([`declared`]) and builds a [`Patch`] for the system image ([`patch`]), which it lays over the
//! image's in-memory copy (the system disk is ephemeral: guest writes never reach the file):
//!
//! - the files [`sim_core::ca_image::image_files`] names, added to the `system` filesystem in the
//!   image's super partition (the CA in the system store and, on API 34+, the init script that has
//!   Conscrypt read it): ext4 through [`emu_ext4::edit`], EROFS (Play Store images from API 34,
//!   #2279) through [`emu_ext4::erofs`];
//! - the `HASHTREE_DISABLED` flag in the top-level vbmeta, so first-stage init sets up no
//!   dm-verity over the changed partition (`fs_mgr`'s `AvbHandle::Open`), and [`BOOTCONFIG`]:
//!   `androidboot.verifiedbootstate=orange`, without which init refuses a vbmeta whose signature
//!   no longer matches (an unlocked device's "verification errors allowed").
//!
//! A boot with no declaration is the image's own: no patch, no flag, no verified-boot state, as
//! stock boots. The research and the options compared are in `docs/research/ca-system-image.md`.

use std::fs::File;
use std::path::{Path, PathBuf};

use sim_core::ca_image::{self, DECLARED_DIR};
use sim_core::cert::Cert;
use sim_core::hostfs::FileExt as _;

use crate::debug_boot::{gpt_partitions, system_partition};

/// What a boot with a patched system image tells the guest: unlocked, so init accepts a vbmeta
/// whose flags changed and honors `HASHTREE_DISABLED`.
pub const BOOTCONFIG: [(&str, &str); 1] = crate::debug_boot::BOOTCONFIG;

/// `AVB_VBMETA_IMAGE_FLAGS_HASHTREE_DISABLED`, in the big-endian `flags` at byte 120 of
/// `AvbVBMetaImageHeader`.
const HASHTREE_DISABLED: u32 = 1;
const VBMETA_FLAGS_AT: usize = 120;

/// `<avd>/simee/system-ca`: the CAs declared for the AVD's image.
pub fn dir(avd_dir: &Path) -> PathBuf {
    crate::state_dir(avd_dir).join(DECLARED_DIR)
}

/// Declares the CA `pem` (PEM or DER text, as `cert_install` takes it) for the AVD's image, from
/// its next boot on: its SHA-256, and whether it was new. A certificate that isn't a CA is refused.
pub fn declare(avd_dir: &Path, pem: &str) -> Result<(String, bool), String> {
    let cert = Cert::parse_text(pem)?;
    if !cert.is_ca {
        return Err(format!("{} is not a CA certificate", cert.label()));
    }
    let dir = dir(avd_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(ca_image::declared_name(&cert.sha256));
    if path.is_file() {
        return Ok((cert.sha256, false));
    }
    // Written aside and renamed in, so a boot reading the directory sees all of it or none.
    let tmp = dir.join(format!(".{}.{}", ca_image::declared_name(&cert.sha256), std::process::id()));
    std::fs::write(&tmp, cert.pem()).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })?;
    Ok((cert.sha256, true))
}

/// Takes back the declaration of the CA whose SHA-256 is `sha256` (64 hex digits, either case):
/// whether there was one. Anything else is refused before it names a path, so a caller's string
/// can't reach outside the declarations' directory. The image trusts the CA until the guest next
/// boots.
pub fn withdraw(avd_dir: &Path, sha256: &str) -> Result<bool, String> {
    let name = ca_image::declared_name(sha256);
    if ca_image::declared_sha(&name).is_none() {
        return Err("not a CA's SHA-256 (64 hex digits)".into());
    }
    let path = dir(avd_dir).join(name);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The CAs declared for the AVD's image, in name order, and what was wrong with any file there
/// that isn't one (left alone, never trusted).
pub fn declared(avd_dir: &Path) -> (Vec<Cert>, Vec<String>) {
    let dir = dir(avd_dir);
    let Ok(read) = std::fs::read_dir(&dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut names: Vec<String> = read.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| !n.starts_with('.')).collect();
    names.sort();
    let (mut certs, mut problems) = (Vec::new(), Vec::new());
    for name in names {
        let Some(sha) = ca_image::declared_sha(&name) else {
            problems.push(format!("{name}: not a <sha256>.pem declaration"));
            continue;
        };
        match std::fs::read(dir.join(&name)).map_err(|e| e.to_string()).and_then(|b| Cert::parse(&b)) {
            Ok(c) if c.sha256 == sha && c.is_ca => certs.push(c),
            Ok(_) => problems.push(format!("{name}: holds another certificate, or one that isn't a CA")),
            Err(e) => problems.push(format!("{name}: {e}")),
        }
    }
    (certs, problems)
}

/// What a boot lays over the system image: writes at byte offsets in the image file, and the
/// paths of the files it adds (for the boot's notice).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    pub writes: Vec<(u64, Vec<u8>)>,
    pub added: Vec<String>,
}

impl Patch {
    /// Whether the boot changes nothing: none is declared, or, through API 33, the image has every
    /// CA already (from API 34 a declaration always brings the init script).
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }
}

/// The patch that makes `system_img` (a GPT disk with `vbmeta` and `super`, an SDK image of API
/// level `api`) trust `certs`. Empty when the image has each already, through API 33. An error says why the
/// image can't take them: no vbmeta to turn verity off in, no system store, no room.
///
/// The `system` filesystem is ext4 (`google_apis` images) or EROFS (Play Store images from API
/// 34, #2279); an EROFS edit takes its new blocks from the zeros between the partition's AVB
/// vbmeta and its footer ([`erofs_free`]).
pub fn patch(system_img: &Path, api: u32, certs: &[Cert]) -> Result<Patch, String> {
    let file = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    let (base, len) = system_partition(&file)?;
    let mut ed = Fs::open(&file, base, len).map_err(|e| format!("the system partition: {e}"))?;
    // System-as-root images keep the store under /system; older ones mount the partition there.
    let root = if ed.list(ca_image::INIT_DIR).is_ok() || ed.list(sim_core::ca_trust::SYSTEM_STORE).is_ok() { "" } else { "/system" };
    let at = |path: &str| path.strip_prefix(root).unwrap_or(path).to_owned();
    let store_dir = at(sim_core::ca_trust::SYSTEM_STORE);
    let names = ed.list(&store_dir).map_err(|e| format!("the system image has no CA store ({e})"))?;
    let store: Vec<(String, String)> = names
        .into_iter()
        .map(|n| {
            let sha = ed.read(&format!("{store_dir}/{n}")).ok().and_then(|b| Cert::parse(&b).ok()).map(|c| c.sha256).unwrap_or_default();
            (n, sha)
        })
        .collect();
    let files = ca_image::image_files(certs, api, &store);
    if files.is_empty() {
        return Ok(Patch::default());
    }
    let mut added = Vec::new();
    for f in &files {
        let dir = at(f.dir);
        ed.add_file(&dir, &f.name, &f.data).map_err(|e| format!("adding {}/{} to the system image: {e}", f.dir, f.name))?;
        added.push(format!("{}/{}", f.dir, f.name));
    }
    let mut writes: Vec<(u64, Vec<u8>)> = ed.writes().into_iter().map(|(off, b)| (base + off, b)).collect();
    writes.push(hashtree_off(&file)?);
    Ok(Patch { writes, added })
}

/// The patch a boot of `avd` lays over its system image for `certs`, or why it can't: what emu's
/// boot plan takes, and what `network_inspect` checks before it declares a CA, so an image that
/// can't take one is refused up front instead of after a reboot. Software mode (an x86_64 image)
/// hands QEMU the image itself; an image that doesn't say its API level is taken as new.
pub fn for_avd(avd: &crate::Avd, certs: &[Cert]) -> Result<Patch, String> {
    for_image(avd, &avd.system_image(), certs)
}

/// [`for_avd`] computed from `system_img`, the image the boot actually reads: a
/// `-writable-system` boot reads the AVD's own copy, whose blocks the guest may have changed, so
/// offsets taken from the SDK's image would land on the wrong bytes (#3593).
pub fn for_image(avd: &crate::Avd, system_img: &Path, certs: &[Cert]) -> Result<Patch, String> {
    if avd.is_x86_64() {
        return Err("software mode (x86_64) gives QEMU the system image itself, so it takes no patch".into());
    }
    let api = avd.api_level().unwrap_or(sim_core::ca_trust::APEX_STORE_SINCE);
    patch(system_img, api, certs)
}

/// The system filesystem being edited: ext4 or EROFS, told apart by EROFS's magic.
enum Fs<'a> {
    Ext4(emu_ext4::edit::Editor<'a>),
    Erofs(emu_ext4::erofs::Editor<'a>),
}

impl<'a> Fs<'a> {
    fn open(file: &'a File, base: u64, len: u64) -> std::io::Result<Fs<'a>> {
        if !emu_ext4::erofs::is_erofs(file, base)? {
            return emu_ext4::edit::Editor::open(file, base, len).map(Fs::Ext4);
        }
        let mut tail = [0u8; 64];
        file.read_exact_at(&mut tail, base + len - 64)?;
        emu_ext4::erofs::Editor::open(file, base, len, erofs_free(&tail, len)).map(Fs::Erofs)
    }
    fn list(&self, path: &str) -> std::io::Result<Vec<String>> {
        match self {
            Fs::Ext4(e) => e.list(path),
            Fs::Erofs(e) => e.list(path),
        }
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Fs::Ext4(e) => e.read(path),
            Fs::Erofs(e) => e.read(path),
        }
    }
    fn add_file(&mut self, dir: &str, name: &str, data: &[u8]) -> std::io::Result<()> {
        match self {
            Fs::Ext4(e) => e.add_file(dir, name, data),
            Fs::Erofs(e) => e.add_file(dir, name, data),
        }
    }
    fn writes(&self) -> Vec<(u64, Vec<u8>)> {
        match self {
            Fs::Ext4(e) => e.writes(),
            Fs::Erofs(e) => e.writes(),
        }
    }
}

/// Where in a logical partition of `len` bytes, whose last 64 bytes are `tail`, an EROFS edit may
/// put new blocks: past the vbmeta that AVB's footer (`AvbFooter`: big-endian
/// `original_image_size`, `vbmeta_offset`, `vbmeta_size` at 12, 20 and 28) names, which avbtool
/// writes after the hashtree and FEC data, and before the footer's own block. A partition with no
/// footer has nothing after its filesystem: the whole range past it (the editor starts at the
/// filesystem's end either way).
pub fn erofs_free(tail: &[u8; 64], len: u64) -> std::ops::Range<u64> {
    if &tail[..4] != b"AVBf" {
        return 0..len;
    }
    let be = |at: usize| u64::from_be_bytes(tail[at..at + 8].try_into().expect("8 bytes"));
    let (image, vbmeta, vbmeta_len) = (be(12), be(20), be(28));
    let start = image.max(vbmeta.saturating_add(vbmeta_len));
    // The footer sits in the partition's last 4 KiB block.
    let end = (len.saturating_sub(64) / 4096) * 4096;
    start.min(end)..end
}

/// The write that sets `HASHTREE_DISABLED` in the image's top-level vbmeta (its GPT `vbmeta`
/// partition): its 4-byte flags.
fn hashtree_off(file: &File) -> Result<(u64, Vec<u8>), String> {
    let mut head = vec![0u8; 64 << 10];
    let n = file.metadata().map_err(|e| e.to_string())?.len().min(head.len() as u64) as usize;
    head.truncate(n);
    file.read_exact_at(&mut head, 0).map_err(|e| e.to_string())?;
    let parts = gpt_partitions(&head)?.ok_or("the system image isn't a GPT disk: no vbmeta to turn dm-verity off in")?;
    let (_, off, size) = parts
        .into_iter()
        .find(|(n, _, _)| n == "vbmeta" || n == "vbmeta_a")
        .ok_or("the system image has no vbmeta partition to turn dm-verity off in")?;
    if size < 256 {
        return Err("the vbmeta partition is too small for a header".into());
    }
    let mut header = [0u8; 256];
    file.read_exact_at(&mut header, off).map_err(|e| e.to_string())?;
    if &header[..4] != b"AVB0" {
        return Err("the vbmeta partition holds no vbmeta (no AVB0 magic)".into());
    }
    let flags = u32::from_be_bytes(header[VBMETA_FLAGS_AT..VBMETA_FLAGS_AT + 4].try_into().expect("4 bytes"));
    Ok((off + VBMETA_FLAGS_AT as u64, (flags | HASHTREE_DISABLED).to_be_bytes().to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::system_img;
    use sim_core::ca_image::{INIT_DIR, RC_NAME};
    use sim_core::ca_trust::SYSTEM_STORE;

    /// `openssl req -x509 -newkey ec -subj "/C=US/O=Example Org/CN=Example Root CA"` (sim-core's
    /// cert tests' root): `0297e8ef.0` in a store.
    const ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";
    const ROOT_SHA256: &str = "f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0";
    /// The same tool's `/CN=leaf.example`, `CA:FALSE`.
    const LEAF: &str = "-----BEGIN CERTIFICATE-----
MIIBgDCCASagAwIBAgIUfCWmW3OsgmMxCSCmu2DYAg9XoucwCgYIKoZIzj0EAwIw
FzEVMBMGA1UEAwwMbGVhZi5leGFtcGxlMB4XDTI2MTEyOTEyMjgyMloXDTI2MTIy
OTEyMjgyMlowFzEVMBMGA1UEAwwMbGVhZi5leGFtcGxlMFkwEwYHKoZIzj0CAQYI
KoZIzj0DAQcDQgAEQXW3kNlSJXHppdCS1JbhMvmGokTFlsVu36mQ0JmgGNXT4UtF
LCbZX6TGkpSNVJ9IiP/F91opAvXdgcVpSsseY6NQME4wHQYDVR0OBBYEFI+jf9oH
LEXCP78i+KYsDEgm3Bf3MB8GA1UdIwQYMBaAFI+jf9oHLEXCP78i+KYsDEgm3Bf3
MAwGA1UdEwEB/wQCMAAwCgYIKoZIzj0EAwIDSAAwRQIhAKE08T0Uepvp4PWfUTNm
7OJBknRpepCk//fc5SDrklLbAiB+r8w5wi5P/hfO8zeLpaRa/+lOSoHdSnivycxc
wpI3ow==
-----END CERTIFICATE-----
";

    fn scratch(tag: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("emu-avd-system-ca-{tag}"))
    }

    /// The image with `patch` laid over a copy, as emu lays it over its in-memory one.
    fn patched(img: &Path, patch: &Patch) -> PathBuf {
        let out = img.with_extension("patched");
        std::fs::copy(img, &out).expect("copy");
        let f = File::options().write(true).open(&out).expect("open");
        for (off, b) in &patch.writes {
            f.write_all_at(b, *off).expect("apply");
        }
        out
    }

    #[test]
    fn declarations_come_and_go_by_sha256_and_only_cas_are_taken() {
        let avd = scratch("declare");
        assert_eq!(declared(&avd), (vec![], vec![]), "none yet, no directory");
        assert_eq!(declare(&avd, ROOT), Ok((ROOT_SHA256.into(), true)));
        assert_eq!(declare(&avd, ROOT), Ok((ROOT_SHA256.into(), false)), "the same CA again");
        assert!(declare(&avd, LEAF).expect_err("not a CA").contains("not a CA"));
        assert!(declare(&avd, "nope").is_err());
        assert!(dir(&avd).join(format!("{ROOT_SHA256}.pem")).is_file(), "under <avd>/simee/system-ca");
        let (certs, problems) = declared(&avd);
        assert_eq!((certs.len(), certs[0].sha256.as_str(), problems.len()), (1, ROOT_SHA256, 0));
        // A stray file, and a declaration naming another certificate, are reported, never trusted.
        std::fs::write(dir(&avd).join("notes.txt"), "x").expect("stray");
        std::fs::write(dir(&avd).join(format!("{}.pem", "0".repeat(64))), ROOT).expect("mismatch");
        let (certs, problems) = declared(&avd);
        assert_eq!(certs.len(), 1);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(withdraw(&avd, ROOT_SHA256), Ok(true));
        assert_eq!(withdraw(&avd, ROOT_SHA256), Ok(false), "already gone");
        assert!(declared(&avd).0.is_empty());
        let _ = std::fs::remove_dir_all(avd);
    }

    /// A SHA-256 is the only thing `withdraw` joins into a path: one that climbs out, or isn't 64
    /// hex digits, is refused and nothing is removed.
    #[test]
    fn withdraw_refuses_anything_but_a_sha256() {
        let avd = scratch("withdraw-shape");
        assert_eq!(declare(&avd, ROOT), Ok((ROOT_SHA256.into(), true)));
        // What `../../x` would have reached: `<avd>/x.pem`, beside the declarations' directory.
        let outside = avd.join("x.pem");
        std::fs::write(&outside, "keep").expect("outside");
        let traversal = format!("../../{}", &ROOT_SHA256[6..]);
        for bad in [
            "../../x",
            "../x",
            "/etc/x",
            traversal.as_str(),
            "",
            &ROOT_SHA256[1..],
            &format!("{ROOT_SHA256}0"),
            &format!("{}g", &ROOT_SHA256[1..]),
        ] {
            let err = withdraw(&avd, bad).expect_err(bad);
            assert!(err.contains("SHA-256"), "{bad}: {err}");
        }
        assert!(outside.is_file(), "nothing outside the directory is touched");
        assert_eq!(declared(&avd).0.len(), 1, "nor the declaration");
        assert_eq!(withdraw(&avd, &ROOT_SHA256.to_uppercase()), Ok(true), "a real SHA-256, in either case");
        let _ = std::fs::remove_dir_all(avd);
    }

    /// API 33: the CA in the store, verity off in vbmeta, and the image file never written.
    #[test]
    fn the_patch_adds_the_ca_to_the_store_and_turns_verity_off() {
        let dir = scratch("api33");
        let (img, base) = system_img(&dir, false);
        let before = std::fs::read(&img).expect("read");
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        let p = patch(&img, 33, std::slice::from_ref(&root)).expect("patch");
        assert_eq!(p.added, [format!("{SYSTEM_STORE}/0297e8ef.0")]);
        assert_eq!(std::fs::read(&img).expect("read"), before, "the image is only read");
        let out = patched(&img, &p);
        let file = File::open(&out).expect("open");
        let len = file.metadata().expect("len").len() - base;
        let r = emu_ext4::read::Reader::open(&file, base, len).expect("ext4");
        assert_eq!(r.list(SYSTEM_STORE).expect("store"), ["0297e8ef.0", "aaaaaaaa.0"]);
        let stored = r.read(&format!("{SYSTEM_STORE}/0297e8ef.0")).expect("CA");
        assert_eq!(stored, ca_image::store_file(&root).into_bytes());
        let mut flags = [0u8; 4];
        file.read_exact_at(&mut flags, 34 * 512 + 120).expect("flags");
        assert_eq!(u32::from_be_bytes(flags), HASHTREE_DISABLED);
        // Patched again (the next boot), the CA is there: nothing to add, no verity change.
        assert!(patch(&out, 33, &[root]).expect("again").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// API 34+: the init script that sends Conscrypt to the system store comes with the CA.
    #[test]
    fn from_api_34_the_init_script_comes_with_it() {
        let dir = scratch("api34");
        let (img, base) = system_img(&dir, true);
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        let p = patch(&img, 35, &[root]).expect("patch");
        assert_eq!(p.added, [format!("{SYSTEM_STORE}/0297e8ef.0"), format!("{INIT_DIR}/{RC_NAME}")]);
        let out = patched(&img, &p);
        let file = File::open(&out).expect("open");
        let r = emu_ext4::read::Reader::open(&file, base, emu_ext4::MIN_SIZE).expect("ext4");
        let rc = String::from_utf8(r.read(&format!("{INIT_DIR}/{RC_NAME}")).expect("rc")).expect("utf8");
        assert_eq!(rc, ca_image::rc_file());
        // No init directory: the image can't take the script, and says so.
        let noinit = scratch("api34-noinit");
        let (img, _) = system_img(&noinit, false);
        let err = patch(&img, 34, &[Cert::parse(ROOT.as_bytes()).expect("root")]).expect_err("no init dir");
        assert!(err.contains(INIT_DIR), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// API 34+, the CA already in the image's system store: Conscrypt reads the APEX store unless
    /// the init script says otherwise, so the script still comes, and the patch isn't empty.
    #[test]
    fn from_api_34_a_ca_the_store_has_already_still_gets_the_init_script() {
        let dir = scratch("api34-has");
        let (img, _) = system_img(&dir, true);
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        // An image whose system store holds the CA already (laid in as API 33 lays it: no script).
        let has = patched(&img, &patch(&img, 33, std::slice::from_ref(&root)).expect("store only"));
        assert!(patch(&has, 33, std::slice::from_ref(&root)).expect("33").is_empty(), "through API 33 the store is the trust");
        let p = patch(&has, 35, &[root]).expect("35");
        assert!(!p.is_empty(), "the CA isn't trusted on API 34+ without the script");
        assert_eq!(p.added, [format!("{INIT_DIR}/{RC_NAME}")]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A Play Store image's EROFS system (#2279): the CA and the init script added in new blocks
    /// past AVB's vbmeta, never over the hashtree, the vbmeta or the footer, and verity off.
    #[test]
    fn an_erofs_system_takes_the_ca_past_avbs_data() {
        let dir = scratch("erofs");
        let (img, base, len) = crate::testing::system_img_erofs(&dir, true);
        let before = std::fs::read(&img).expect("read");
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        let p = patch(&img, 36, std::slice::from_ref(&root)).expect("patch");
        assert_eq!(p.added, [format!("{SYSTEM_STORE}/0297e8ef.0"), format!("{INIT_DIR}/{RC_NAME}")]);
        assert_eq!(std::fs::read(&img).expect("read"), before, "the image is only read");
        // What AVB keeps after the filesystem: from its end through the vbmeta, and the footer.
        let mut tail = [0u8; 64];
        tail.copy_from_slice(&before[(base + len - 64) as usize..(base + len) as usize]);
        let free = erofs_free(&tail, len);
        let fs_end = u64::from_be_bytes(tail[12..20].try_into().expect("8"));
        for (off, b) in &p.writes {
            if *off < base {
                continue; // vbmeta's flags
            }
            let (from, to) = (off - base, off - base + b.len() as u64);
            assert!(to <= fs_end || (from >= free.start && to <= free.end), "a write at {from}..{to} of the partition");
        }
        let out = patched(&img, &p);
        let file = File::open(&out).expect("open");
        let ed = emu_ext4::erofs::Editor::open(&file, base, len, 0..0).expect("erofs");
        assert_eq!(ed.list(SYSTEM_STORE).expect("store"), ["0297e8ef.0", "aaaaaaaa.0"]);
        assert_eq!(ed.read(&format!("{SYSTEM_STORE}/0297e8ef.0")).expect("CA"), ca_image::store_file(&root).into_bytes());
        assert_eq!(String::from_utf8(ed.read(&format!("{INIT_DIR}/{RC_NAME}")).expect("rc")).expect("utf8"), ca_image::rc_file());
        let mut flags = [0u8; 4];
        file.read_exact_at(&mut flags, 34 * 512 + 120).expect("flags");
        assert_eq!(u32::from_be_bytes(flags), HASHTREE_DISABLED);
        // Through API 33, patched again, the store has it: nothing to add.
        assert!(patch(&out, 33, &[root]).expect("again").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// No AVB footer: new blocks go right after the filesystem.
    #[test]
    fn an_erofs_system_without_a_footer_grows_past_its_end() {
        let dir = scratch("erofs-nofooter");
        let (img, _, _) = crate::testing::system_img_erofs(&dir, false);
        let p = patch(&img, 33, &[Cert::parse(ROOT.as_bytes()).expect("root")]).expect("patch");
        assert_eq!(p.added, [format!("{SYSTEM_STORE}/0297e8ef.0")]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn erofs_free_starts_past_avbs_vbmeta_and_ends_before_the_footer() {
        let mut tail = [0u8; 64];
        assert_eq!(erofs_free(&tail, 1 << 20), 0..1 << 20, "no footer");
        tail[..4].copy_from_slice(b"AVBf");
        // The Play image's own: android-36 google_apis_playstore, system's footer.
        tail[12..20].copy_from_slice(&514_727_936u64.to_be_bytes());
        tail[20..28].copy_from_slice(&522_891_264u64.to_be_bytes());
        tail[28..36].copy_from_slice(&1664u64.to_be_bytes());
        assert_eq!(erofs_free(&tail, 643_555_328), 522_892_928..643_551_232);
        // A footer naming more than the partition holds leaves no room.
        tail[20..28].copy_from_slice(&u64::MAX.to_be_bytes());
        let r = erofs_free(&tail, 1 << 20);
        assert!(r.is_empty(), "{r:?}");
    }

    #[test]
    fn nothing_declared_or_no_vbmeta_changes_nothing() {
        let dir = scratch("none");
        let (img, _) = system_img(&dir, false);
        assert!(patch(&img, 33, &[]).expect("nothing").is_empty());
        // A vbmeta partition without a header: refused before anything is laid over the image.
        let mut disk = std::fs::read(&img).expect("read");
        disk[34 * 512..34 * 512 + 4].copy_from_slice(b"\0\0\0\0");
        std::fs::write(&img, &disk).expect("write");
        let err = patch(&img, 33, &[Cert::parse(ROOT.as_bytes()).expect("root")]).expect_err("no vbmeta");
        assert!(err.contains("AVB0"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
