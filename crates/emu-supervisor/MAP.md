# crates/emu-supervisor: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Answers the system calls Android needs and a container without host root can't make, from a process outside the container, through seccomp user notification (#210). `emu-container`'s helper starts it (`start`), and hands it the container's calls just before `/init` (`hand_over`). Linux only, but for `attr`, `errno`, `filter`, `loops`, `nft`, `rules`, `status`, `table` and `usage`, which are pure. It is no security boundary.

- `attr.rs` (`bpf()`'s arguments and the info structures it writes, by the kernel's offsets; pure)
- `caller.rs` (`Caller`: the thread whose call waits: its memory, descriptors, paths inside its root, thread ids, and running something in its mount namespace)
- `errno.rs` (the error numbers the answers use)
- `filter.rs` (the classic BPF program that says which calls wait, and the system call numbers of both architectures; pure)
- `loops.rs` (loop devices that are only a table of files, for `apexd`; pure)
- `mounts.rs` (init's `/proc`, `/sys` and `bpf`, an APEX's directory in place of its loop device, and stand-ins for what `/dev` and `/proc/sys` lack)
- `nft.rs` (the nftables messages that block and count apps' traffic, and the kernel's answers; pure)
- `rules.rs` (Android's per-app firewall from its BPF maps: which uids may not use the network; pure)
- `serve.rs` (the loop that takes one waiting call at a time and answers it: loop devices, BPF, limits, priorities, socket buffers, DMA-BUF heaps, timers)
- `start.rs` (starting the supervisor, passing it the filter's listener, and closing the launcher's descriptors)
- `status.rs` (thread ids and id maps read from `/proc`; pure)
- `sys.rs` (the crate's only `unsafe`: `seccomp`, its listener's `ioctl`s, `unshare(CLONE_FS)`, `prlimit`, `close_range`, and a TAP device for `emu-container`)
- `table.rs` (BPF maps, programs and attachments kept in memory, with limits on what a container may store; pure)
- `traffic.rs` (the netlink socket: puts the rules in force and brings the usage maps up to date)
- `usage.rs` (what each app sent and received, added to the maps Android reads; pure)
