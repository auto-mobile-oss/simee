# crates/emu-container: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the container backend's host side, safe Rust (Android's userspace in a container on the host's kernel, #210): `probe.rs` (binderfs, memfd, cgroups v2, user namespaces, overlayfs, each missing piece with its fix, over an injectable `/proc` and `/sys` view)

- `apex.rs` (the image's APEX packages unpacked with it, their ext4 read in-process, for the supervisor to bind where Android would mount a loop device)
- `bin/` (`simee-container-helper.rs`, the launcher's helper (`helper.rs`) as an executable for tests and for packaging next to `emu`)
- `cgroup.rs` (the container's own control group: a delegated systemd scope, the user's or root's, handed to container root)
- `helper.rs` (`pivot_root`, `become-root` and parent-death, via rustix's safe wrappers). Tests use fake trees; `SIMEE_E2E_CONTAINER=1` runs the launcher against the host's kernel.
- `image.rs` (the official Redroid image pinned by SHA-256; a download only on request)
- `launch.rs` (the namespaces, id maps, mounts and `/init` arguments as data, run through `unshare(1)`; container root is a subordinate id, never the user's uid or root's)
- `net.rs` (the container's own network namespace: a TAP device for simee's NAT, pasta, slirp4netns or a veth pair, adb only on `127.0.0.1`)
- `reach.rs` (what a user's container needs from under a directory closed to other users, such as their home, put back at its path inside the container's mount namespace)
- `select.rs` (KVM, then container, then `tcg`, software mode; `-backend` overrides; `choose` is the one call `apps/emu` makes)
- `tap.rs` (`eth0` as a TAP device made by a helper inside the container's namespaces, which also connects adb over the guest's loopback)
