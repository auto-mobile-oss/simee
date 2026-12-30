# crates/sim-apple-tooling: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The iOS tooling and Xcode host logic, a crate above `sim-core` (#2640): the Xcode in use, the Apple tooling inventory and check, guided setup, runtime staging, iOS cleanup and goldens. Its tests read the simctl and xcodes fixtures in `crates/sim-core/testdata/`.

- `apple_cleanup.rs`: `tooling_cleanup` on iOS (#864): which caches and runtimes an Apple cleanup may offer, judged from the inventory, and why anything else stays
- `apple_setup.rs`: guided Apple setup (#1357): the plan (an Xcode through the browser, or an installed xcodes, its license, first launch, runtimes) as exact commands, its consent token and reconciling a resumed run; tests in `apple_setup_tests.rs`
- `apple_setup_tests.rs`: `apple_setup`'s tests
- `apple_tooling.rs`: `simctl runtime match list`/`list devices` and `xcodes` output: the Apple tooling inventory, SDK-to-runtime mismatches and check (the runtime list itself is `sim_core::apple_runtime`)
- `apple_tooling/stage.rs`: what staging and adding a simulator runtime decide (#867): runtime items, the `xcodebuild`/`simctl` commands, the export's disk image, `match set` after an add, and whether a running device blocks a delete
- `fake_http.rs`: a local HTTP server for tests of the runtime download (feature `testing`): serves bodies by path, honors `Range` unless told not to, keeps the requests with their headers, and answers a path's next requests as a test says (a status, a redirect, a transfer cut short, stalled or trickled)
- `fake_metadata.rs`: a local instance metadata service for this crate's tests (#6184): IMDSv2 tokens, credentials that change in turn, and answers a test sets
- `fake_s3.rs`: a local S3-compatible store for tests of a cache that is written to (feature `testing`): objects, multipart uploads and `If-None-Match`, the digest of each body checked, and requests refused, done without an answer or overtaken by another host as a test says
- `fake_xip.rs`: `.xip` archives built in a test (feature `testing`): xar with its checksums, pbzx, odc cpio; no signature
- `ios_golden.rs`: iOS goldens, #1100: the registry `<state dir>/ios-goldens.json`, changed only under its lock by read-modify-write; a golden stale when its runtime's build changed; the profile its one boot ran with (#2736), rebuilt when another is asked for; what `golden_ensure` does; clone names; never in `boot_many`'s set; the clone and build locks
- `prebuilt.rs`: simulator helpers a release ships already built in `ios-helpers/` (#3666), taken by their source-hashed names before anything is compiled
- `project_pins.rs`: a project's `.simee/tooling.toml` (#3663: `xcode`, `xcode_xip_sha256`, `runtimes`, `android`), the nearest found walking up from the working directory (a broken one stops the walk), and the rule that a runtime a pin names is kept from cleanup and reclaim
- `project_xcode.rs`: the Xcode a project's `.xcode-version` or `.simee/tooling.toml` selects (#3662): the walk up to the home folder or the repository's root, and the pick among the installed Xcodes (a newer one of the same major stands in, with a warning), and apart from that the digest the nearest `.simee/tooling.toml` has for a release's `.xip`; the same pick lives in `scripts/xcode-env.sh`; tests in `project_xcode_tests.rs`
- `runtime_catalog.rs`: Apple's public runtime catalog (#3663): parse `index2.dvtdownloadableindex` and resolve an OS version or build to its asset (URL or MobileAsset, size, architectures, host limits; arm64 by default); fixture in `testdata/`
- `runtime_fetch.rs`: fetching a runtime without `xcodebuild` (#3663): the `source` choice, the shared cache's layout and manifest, verification of size and SHA-256, safe file names, URL rules and the bounded `curl` download, whose address and headers go to curl on its standard input; `xcode_install` downloads through it too; tests in `runtime_fetch_tests.rs`
- `runtime_fetch/aws_credentials.rs`: where an S3 store's credentials and region come from (#6014): the environment, else the AWS CLI under a time limit, or the instance's role when the host is set to (#6184)
- `runtime_fetch/instance_role.rs`: the credentials of an EC2 instance's role and its region from the metadata service (#6184): IMDSv2 only, a fixed address, no proxy or redirect, short limits; kept until shortly before they end, one refresh for calls at once; tests in `runtime_fetch/instance_role_tests.rs`
- `runtime_fetch/instance_role_tests.rs`: `instance_role`'s tests, against a local stand-in
- `runtime_fetch/s3.rs`: a cache, or an Xcode's `.xip`, on an S3-compatible store (#6014): the location, endpoint and key rules, an object's address, its signed download (resumed, retried, credentials replaced before they end and after a refusal), and the list of a prefix; tests in `runtime_fetch/s3_tests.rs`
- `runtime_fetch/s3/write.rs`: storing a runtime in a bucket (#6104): the image first, in parts, and the manifest last and only where there is none; an upload that fails or is canceled is aborted, and an entry with another image is reported; tests in `runtime_fetch/s3/write_tests.rs`
- `runtime_fetch/s3/write_tests.rs`: `s3::write`'s tests, against the local store
- `runtime_fetch/s3_tests.rs`: `s3`'s tests, against a local server
- `runtime_fetch/sigv4.rs`: AWS Signature Version 4 as headers (#6014), pure, checked with AWS's published vectors
- `runtime_fetch_tests.rs`: `runtime_fetch`'s tests, against a local server
- `tooling_apply.rs`: what stage, apply and rollback decide before touching a file: disk-space estimate, the policy's answer as a gate, whether a running device uses the target, the Android golden rebuild plan; #862
- `xcode.rs`: which Xcode simee uses: the pure choice among `DEVELOPER_DIR`, the project's file, simee's own pin (#866, `tooling_xcode`), the selection and installed apps, ties to the non-beta then the smaller path
- `xcode_download.rs`: getting an Xcode's `.xip` through the user's browser (#3662): the fixed address and the checked path from the release list, the names a browser gives the file, which file is whole, and the bounded wait over an injected desk (browser, clock, cancel); tests in `xcode_download_tests.rs`
- `xcode_download_tests.rs`: `xcode_download`'s tests, with a fake browser and clock
- `xcode_host.rs`: its filesystem probe, once per process, and the pin file `<state dir>/xcode-pin` read on every call, from `sim_core::state_dir`, and `xcrun()`/`apply` giving children `DEVELOPER_DIR`; the same order lives in `scripts/xcode-env.sh`, which the scripts source
- `xcode_install.rs`: installing an Xcode from a `.xip` (#3662): the request, its source (a file or a folder, an https address, a bucket), the names Apple gives a `.xip`, the strict reading of `pkgutil`'s answer, and what is asked of the host; tests in `xcode_install_tests.rs`
- `xcode_install/run.rs`: the install: private staging beside the destination under a lock, one copy or download, digest, signature and checksums before expanding, the native or stock reader, the app's checks, and a rename that replaces nothing; tests in `xcode_install/run_tests.rs`
- `xcode_install/run_tests.rs`: `run`'s tests: archives from `fake_xip`, a host that answers for Apple's tools, a local server and store
- `xcode_install_tests.rs`: `xcode_install`'s tests
- `xcode_pkg.rs`: the CoreSimulator an Xcode installs (#3169), read from its `XcodeSystemResources.pkg`: the xar header, the zlib table of contents and `PackageInfo`'s CoreSimulator bundle, pure parses plus one bounded read that skips the payload
- `xcode_prepare.rs`: the privileged part of an Xcode's setup (license, first launch, `xcode-select`) as an idempotent script for an administrator, and who can use sudo, told without running it (#6016)
- `xcode_releases.rs`: the published Xcode releases (#3662) from xcodereleases.com's `data.json`: tolerant parse, a 24 h cache decision with fakes for clock and fetch, a size-capped `curl` fetch; fixture in `testdata/xcodereleases.json`
- `xcode_remove.rs`: whether an installed Xcode may be removed (#3662): refuses the one in use, simee's pin, a project's `.xcode-version`/`tooling.toml` pin (naming the file) and one a booted device runs from, all at once; the Trash destination and the macOS-only move
- `xcode_version.rs`: a project's `.xcode-version` (xcodes' convention, #3662): parse the release (`16.0 Beta 3`), find the nearest file walking up, and say where the pin came from; an unparsable nearest file stops the walk
- `xip.rs`: the in-process `.xip` reader (#3662): xar table of contents, pbzx chunks decoded by xz on worker threads, a streaming odc cpio writer in archive order whose threads compress the files (`emu_sparse::compress`, #6194); refuses paths leaving the destination; `check` compares the archive's own checksums (table of contents, `Content`) and adds up the expanded size; the signature is `xcode_install`'s
- `xip_tests.rs`: `xip`'s tests, on archives from `fake_xip`
