# The simee CA through emu's system image (#713)

HTTPS inspection on Android puts simee's CA in the guest's system store at runtime, as root
(`docs/research/ca-trust.md`, `crates/sim-android/src/inspect.rs`). That fails twice: Play Store
images (`google_play`, user builds) have no `su`, and a guest reboot drops the tmpfs and bind
mounts. emu owns the guest's disks, kernel arguments and ramdisk, so it can give the image the CA
itself. This note compares the ways to do that and records the one built.

## What Android requires

- **File naming and contents.** Each file in `/system/etc/security/cacerts` is
  `<subject_hash_old>.<n>`: OpenSSL's old subject hash (the first four bytes, little-endian, of
  the MD5 of the subject Name's DER) and a counter for collisions. Conscrypt finds an issuer by
  that name. AOSP's `system/ca-certificates/files/*.0` hold the PEM and then the text of
  `openssl x509 -text -fingerprint`. Conscrypt reads the first PEM block. Files are root-owned,
  mode 0644, labeled `u:object_r:system_security_cacerts_file:s0`. Every domain may read that
  label (`domain.te`: `allow domain system_security_cacerts_file:file r_file_perms`).
- **API 34+.** Conscrypt's `TrustedCertificateStore` reads `/apex/com.android.conscrypt/cacerts`
  when the SDK level is 34 or above and the directory isn't empty, unless the Java system property
  `system.certs.enabled` is `true`. Then it reads `$ANDROID_ROOT/etc/security/cacerts` again
  (`shouldUseApex` in [TrustedCertificateStore.java][tcs]; the same switch is described by
  [NVISO][nviso]). The APEX payload is signed and verified by apexd. A file can't be added to it.
- **Verified boot.** Emulator images are GPT disks holding `vbmeta` and `super`. First-stage init
  sets up dm-verity on each logical partition from the vbmeta hashtree descriptors, so a changed
  block of `system` fails to read. In `fs_mgr`'s [`AvbHandle::Open`][fs_avb]:
  - `IsAvbPermissive()` is true when `androidboot.verifiedbootstate` is `orange` (an unlocked
    device). It decides whether verification errors are allowed: a vbmeta whose signature no
    longer matches after an edit, and a digest that differs from `androidboot.vbmeta.digest`.
  - With the top-level vbmeta's `AVB_VBMETA_IMAGE_FLAGS_HASHTREE_DISABLED` set, the handle's
    status is `kHashtreeDisabled`, and `SetUpAvbHashtree` returns `kDisabled` for every partition:
    no dm-verity.
  - libavb has no rule of its own against flags on a locked device ([avb_slot_verify.c][avb]).
    `fs_mgr` refuses a changed vbmeta through the signature check unless permissive.
- **init and SELinux.** init's policy lets it `mounton` `system_file` and a few other labels,
  not `system_security_cacerts_file` or the APEX's directories (`init.te`). An init script can set
  properties before zygote starts (`on early-init`), and zygote passes `dalvik.vm.extra-opts` to
  the runtime, whose `-D` options become Java system properties in every app.

## Options

| | How | Root | Survives reboot | Play images | Cost |
| --- | --- | --- | --- | --- | --- |
| A. Runtime tmpfs (today) | `su` mounts a tmpfs over the store, bind-mounts it over the APEX store in each app's namespace | yes | no | no | none on the host |
| B. Debug ramdisk + `adb root` | `-debug-boot`'s ramdisk (`force_debuggable`, userdebug policy) on each boot, then A as root | adbd root | only if something re-runs A after each boot | yes | the device is debuggable (`ro.debuggable=1`), a second system image to download, a host process re-applying A after every reboot |
| C. Ramdisk-only init hook | append files to the initramfs | no | — | — | doesn't work: first-stage init frees the ramdisk at `switch_root`; only `force_debuggable`'s two files and the ramdisk's `build.prop` are carried over |
| D. Bind mount from an init script | an `.rc` that bind-mounts a CA directory over the APEX store | no | yes | yes | init may not `mounton` the store's label (SELinux); the `.rc` has to be on a verified partition anyway |
| **E. Patch over the system image (built)** | emu adds the CA file (and on 34+ an `.rc` setting `system.certs.enabled`) to the `system` ext4 in its in-memory copy, sets `HASHTREE_DISABLED` and reports the boot `orange` | no | yes, every boot while declared | yes | the boot reads as unlocked (`ro.boot.verifiedbootstate=orange`) while a CA is declared; the ext4 edit must fit the image's free inodes, blocks and directory slack |

E is the only option that works without root and survives a reboot. B gets root, but at the price of a
debuggable device and a host-side watcher. C can't work. D still needs a verified partition
changed, and init isn't allowed the mount.

## What was built

- `sim_core::ca_image`: the file name and contents (PEM, then the certificate's text), the init
  script (`on early-init` → `setprop dalvik.vm.extra-opts "${dalvik.vm.extra-opts:- } -Dsystem.certs.enabled=true"`,
  keeping any options the image sets), and which files an image of an API level gets. The
  default is one space because init's `expand_props` treats an empty one (`${name:-}`) as none
  and fails the command when the property is unset, as it is on stock images (#1787); zygote
  skips the leading space when it splits the options.
- `emu_ext4::edit`: adds a file (or directory) to an existing ext4 as whole-block writes. The image
  file is only read. The new file's owner, mode and SELinux label are copied from a sibling. It
  supports `metadata_csum`, `uninit_bg`, hashed directories and shared xattr blocks. Nothing
  grows, and a filesystem without room is an error. Its e2fsprogs tests build images with
  `mke2fs -d` in each feature set Android uses and check the result with `e2fsck -fn`.
- `emu_avd::system_ca`: declarations in `<avd>/simee/system-ca/<sha256>.pem`, and the patch for an
  image (the ext4 writes at the system partition's offset in super, plus the vbmeta flags).
- emu: every boot plan (`BootPlan::new`, which runs again after a guest reset) reads the
  declarations. When the image takes them, the system disk's patch is preloaded into its ephemeral
  overlay (`Disk::preload`) and bootconfig gets `androidboot.verifiedbootstate=orange`. When it
  can't, the boot goes on without the CA and prints why.
- `sim_android::inspect::{trust_through_image, distrust_through_image, image_trusts}`: what the
  inspect on/off path calls for an AVD emu runs. The CA is trusted from the guest's next boot.
- On API 34+ the init script comes whenever a CA is declared, even one the image's system store
  holds already: without it Conscrypt reads the APEX store. It replaces the trust store rather
  than adding to it. On `google_play` images Play system updates keep the APEX store current, so
  while a CA is declared, CAs Google has since distrusted are trusted again and newer ones are
  missing (#1732).
- API 34's Conscrypt honors `system.certs.enabled` (#1787, verified on an emu-booted API 34
  `google_apis` arm64 AVD). With a CA declared and the guest rebooted, `simee-ca.rc` ran at
  early-init with no error and `dalvik.vm.extra-opts` read `  -Dsystem.certs.enabled=true`. An
  `HttpsURLConnection` probe started through `app_process` (the runtime start path that reads
  `dalvik.vm.extra-opts`) got 200 from a host server whose certificate the CA signed. With the
  property cleared, the same probe failed with `Trust anchor for certification path not found`.
  An installed app's request hasn't been tried, and Settings > Trusted credentials > System
  doesn't list the CA.
- API 36's Conscrypt honors it too (#1732, an emu-booted API 36 `google_apis` arm64 AVD, its
  Conscrypt module at version 360527520). The image's system ext4 had room for both files
  (`28399a1d.0` labeled `system_security_cacerts_file`, `simee-ca.rc` labeled `system_file`),
  the boot read `orange`, and the same `app_process` probe got 200 from a server the CA signed.
  On that fresh image the system store held the same 149 files as the APEX store, byte for byte,
  plus the CA: the two stores drift apart only once a Play system update replaces the module.
  With the declaration taken back and the guest rebooted (`adb reboot`, the same emu process),
  the files, the property and `orange` were gone and the probe failed with `Trust anchor for
  certification path not found`.

## Play Store images: EROFS (#2279)

From API 34 the Play Store images' `system` is EROFS, which `emu_ext4::edit` can't take. On the
android-36 `google_apis_playstore` arm64 image (revision 7) the `system` logical partition is
643,555,328 bytes and its EROFS 514,727,936 (125,666 blocks of 4 KiB, `SB_CHKSUM`, `MTIME` and
`XATTR_FILTER`, lz4 compression for big files only; directories and the store's files are
uncompressed `FLAT_INLINE` with a shared SELinux xattr). After it, as avbtool lays them, come
the hashtree, then the partition's own vbmeta (1,664 bytes at 522,891,264, named by the AVB footer
in the last 64 bytes); the 120 MB from there to the footer's block are zeros.

The routes compared:

- **The APEX store** (`/apex/com.android.conscrypt/cacerts`): the APEX is signed and apexd checks
  it whatever the verified-boot state. No boot-time property, bootconfig key or extra image adds
  a CA to it.
- **A ramdisk-carried init script with a bind mount**: option C and D above: first-stage init
  frees the ramdisk, and init may not mount over the store's label.
- **overlayfs over `/system`** (`adb remount`'s mechanism): compiled out of user builds
  (`ALLOW_ADBD_DISABLE_VERITY`), which Play images are.
- **The user store with `network_security_config`**: only apps that opt in (debuggable or
  configured builds), and the user store is root's on a Play image.
- **Rebuilding the EROFS image** with the CA: no `mkfs.erofs` on a stock Mac and no pure-Rust
  writer in the workspace; it would also mean decompressing and recompressing every file.
- **Editing the EROFS in place (built)**: `emu_ext4::erofs` adds a file the way `edit` does for
  ext4, as blocks laid over emu's in-memory copy. EROFS addresses an inode by its offset from the
  metadata area, so a new inode can sit in any block past it: each new file gets a block of its
  own past the vbmeta, its header and xattrs copied from a sibling (so the label is the
  sibling's shared one), its data inline. The directory's entries are written again, sorted, into
  new blocks, and its inode (where it was) is pointed at them as `FLAT_PLAIN`. The superblock's
  `blocks` and `inos` grow and its CRC-32C is computed again. Verity is off as for ext4, so the
  hashtree no longer has to match.

Checked on an emu-booted API 36 `google_apis_playstore` AVD (2026-12-07): the boot read
`orange`, `/system/etc/security/cacerts/<hash>.0` was there labeled
`system_security_cacerts_file` (150 files against the APEX store's 149) and
`/system/etc/init/simee-ca.rc` labeled `system_file`, `dalvik.vm.extra-opts` read
`-Dsystem.certs.enabled=true`, and `df /` counted the grown filesystem. Through
`network_inspect`, a plain `HttpsURLConnection` app (targetSdk 34, no network security config)
got 200 from `https://example.com/` and the flow was `decrypted`; again after a second reboot;
after `off` and a reboot the CA was gone from the store.

## x86_64 images on Linux (#4728)

The same patch goes over an x86_64 image's in-memory disk. Checked on a GitHub runner with KVM, 2026-12-29
([run](https://github.com/auto-mobile-oss/simee/actions/runs/52609189135)), on API 35 and 36 `google_apis` (ext4) and API 36
`google_apis_playstore` (EROFS), each with `trust: "image"`. After a reboot the boot read `orange`, the store had one certificate more,
and an `HttpsURLConnection` through the proxy got an answer from `https://example.com` under a certificate the simee CA issued, with
its status and URL in `network_flows`. After `off` and another reboot the CA and the init script were gone and the site's own
certificate was back. The SDK's `system.img` had the same SHA-256 before and after.

## Not yet verified on a device

- Play Store images of other API levels (34, 35, 37), and API 30's (likely ext4).
- Chrome reads only the user store, which this path doesn't write (its first-run screen wasn't
  passed in the check above).

[tcs]: https://github.com/google/conscrypt/blob/master/platform/src/main/java/org/conscrypt/TrustedCertificateStore.java
[nviso]: https://blog.nviso.eu/2025/06/05/intercepting-traffic-on-android-with-mainline-and-conscrypt/
[fs_avb]: https://android.googlesource.com/platform/system/core/+/refs/heads/main/fs_mgr/libfs_avb/fs_avb.cpp
[avb]: https://android.googlesource.com/platform/external/avb/+/refs/heads/main/libavb/avb_slot_verify.c
