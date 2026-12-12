# simctl failure captures

Copied from AutoMobile (Apache-2.0, see LICENSE) at commit `70ee1eb20e`,
`test/fixtures/ios-simctl/`: the five `failures/*.stderr.txt` files, `provenance.jsonc`
(which covers the whole fixture set; this directory keeps only the failure captures) and
the README section below (the files sit in this directory, not in `failures/`).

- `failures/*.stderr.txt` (#14116): verbatim simctl stderr quoted in the #14116 capture
  comment (macOS 26.6.2, Xcode 26.6 (17F113), iOS 27.0 runtime, `iPhone 18 Pro` spare
  simulator). The host already replaced the device id with `<UDID>`, the home directory
  user with `<user>`, and the bad-device argument with `<arg>`. Exit codes, which the
  files do not carry: `boot-already-booted-405`, `shutdown-already-shutdown-405` and
  `erase-booted-405` exit 149; `boot-invalid-device` exits 148;
  `boot-data-missing-on-disk` (after removing the device's `data/` subtree) exits 2.
