# crates/emu-sdk: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Java-free provisioning: repository manifests, verified downloads, the on-demand gfxstream renderer

- `adb.rs` (`adb` and `fastboot` for arm64 Linux, built by simee from AOSP sources where Google ships none: pinned in `adb-pin.txt` by size and SHA-256, installed as `platform-tools` through the usual stage and rollback, #2238)
- `archive.rs` (the SDK's zip archives read in-process with the `zip` crate, one code path on every host, Windows included, #3671: member listing that refuses names leaving the directory, extraction with Unix modes and links (a copy of the target on Windows), the sparse stream for disk images, `unzip`-style wildcards for the renderer's members)
- `cache.rs` (the shared download cache, #3673: archives named by sha1 in `SIMEE_SDK_CACHE`, `lookup` verifying and evicting a bad entry, `store` through a temporary file and a rename, `evict_to` a size cap, least recently used first)
- `dhu.rs` (Android Auto's Desktop Head Unit (SDK package `extras;google;auto`), fetched only on request after the license is accepted, never bundled)
- `fork.rs` (the gfxstream renderer from simee's fork, auto-mobile-oss/gfxstream: `renderer-pin.txt` pins one release tag with a size and SHA-256 per host; installed through the verified download as an overlay of Google's `lib64` under `simee/renderer-fork/<tag>`; `Preference` picks it or Google's prebuilt: the fork by default on Linux, Apple silicon Macs and arm64 Windows, Google's elsewhere, #3098; the pin has an archive for each of macOS, Linux and Windows on x86_64 and arm64, #4248; `lavapipe-pin.txt` pins simee's lavapipe the same way and the install lays it into the same overlay, each part fetched only when no installed overlay already holds it, #4158)
- `hostart.rs` (the pinned runtimes behind `host_test`, #4486: R8's host ART 15 for Linux, simee's own host ART 16 for a Mac (#5102), and layoutlib 15.0.1's native runtime, each by size and SHA-256 through the verified download; only the 92 MB a run loads of the 979 MB archive is unpacked into `<sdk>/simee/host-art/<release>`, layoutlib's library, ICU data, keyboard and fonts from its jar, and the archive deleted)
- `license.rs` (the one check every SDK package download goes through, #3029 and #3622: names the license (title and URL), then accepts it by an acceptance recorded in `<sdk>/licenses/<id>` the way `sdkmanager --licenses` records it (the SHA-1 of the license text after sdkmanager's whitespace normalization, so either tool's acceptance counts for the other), a flag, `SIMEE_ACCEPT_ANDROID_SDK_LICENSE`, or a yes at a terminal, and otherwise refuses naming the next action; a preview package names its own license)
- `local.rs` (an installed package's revision and who installed it)
- `manifest.rs` (Google's SDK repository manifests (`repository2-3.xml`, `sys-img2-3.xml`, `addons_list-5.xml`): each package's path, revision, channel and archives)
- `pinned.rs` (one file pinned by size and SHA-256 fetched with the resumable download and moved into place only once verified (`Sdk::fetch_pinned`), and the size-then-hash check `tracing.rs` shares; a speech model's files for `audio_transcribe`, #2952)
- `renderer.rs` (the host renderer (gfxstream) fetched on demand from the `emulator` package: only `lib64`, into `<sdk>/simee/renderer/<revision>`)
- `stage.rs` (stage, then apply: `staged/` with `staged.json`, one rollback copy per package in `simee/previous/` kept until the next apply or 7 days, `rollback`, `prune` (also of interrupted runs' leftovers), `history.jsonl`, a per-package `File::lock` held across stage and apply). No hypervisor crate: `sim-api` can link it.
- `testing.rs` (helpers for tests here and in crates that provision (feature `testing`): stored zips, tool presence checks)
- `tests.rs` (the crate's offline tests: the whole install path over `file://` URLs, fake renderer installs and zip fixtures)
- `tracing.rs` (`libtracing_perfetto.so` from Google's Maven on `emu -provision-tracing`: pinned size and SHA-256 per version, #730)
- `update.rs` (which installed packages have a newer revision in the repository, by the channels each follows (`tooling_check`, #860))
