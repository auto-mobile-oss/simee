# rust-vmm's vhost and vfio-user crates for software mode's servers

Research for [#2725](https://github.com/auto-mobile-oss/simee/issues/2725). **History:** v0.6.0 was the last release with QEMU,
and these servers went with it (#5252). Software mode on
Linux (QEMU under TCG as the frontend, issue #55) reaches emu's devices through two protocol
servers that simee wrote itself:

- `crates/emu-vmm/src/vhost_user.rs` (1250 lines, about 440 of them tests) serves seven virtio
  devices over vhost-user: vsock, console, net, touch, keyboard, rotary and the GPU
  (`crates/emu-vmm/src/soft.rs`).
- `crates/emu-vmm/src/vfio_user.rs` (793 lines, about 175 of them tests) serves two PCI functions
  over vfio-user: the goldfish address space and the goldfish pipe's carrier.

The question was whether rust-vmm's crates should replace them, for robustness rather than speed.
[#2266](https://github.com/auto-mobile-oss/simee/issues/2266), a QEMU abort in this area, was
the reason to ask. The virtqueue, the bus and guest memory stay simee's own code, as the issue
says. `vm-memory` and `virtio-queue` would have to be bent around `hv_vm_map` discard, Windows
and the 4 KiB/16 KiB page split, and the VMM takes under 2% of host samples.

**Decision: no-go for all three crates.** Keep both servers hand-written. Revisit if one of the
conditions in [When to look again](#when-to-look-again) comes true.

## What was read and run

On 2026-12-09, on a 4-vCPU Linux cloud VM (rustc 1.97, a cold cargo cache for each probe crate),
from `main` at the commit this document was added on:

- The two servers and how `soft.rs` wires them.
- The sources of `vhost` 0.18.1, `vhost-user-backend` 0.24.1 and `vfio_user` 0.1.8, the current
  releases on crates.io (published 2026-11-13, 2026-11-13 and 2026-11-19).
- One throwaway crate per candidate with the dependency below, then `cargo tree -e normal` and a
  clean `cargo build` (debug):

  ```toml
  vhost = { version = "0.18.1", default-features = false, features = ["vhost-user-backend"] }
  vhost-user-backend = { version = "0.24.1", default-features = false }
  vfio_user = { version = "0.1.8", default-features = false }
  ```

The line counts under "Lines removed" are estimates made by reading the code. Nothing was ported.

## Protocol features simee uses

vhost-user, as `vhost_user.rs` implements it against QEMU 11.1:

| Area | What simee does |
| --- | --- |
| Frontend requests | `GET/SET_FEATURES`, `SET_OWNER`, `RESET_OWNER`, `RESET_DEVICE`, `SET_MEM_TABLE`, `GET_MAX_MEM_SLOTS`, `ADD_MEM_REG`, `REM_MEM_REG`, `SET_VRING_NUM/ADDR/BASE/KICK/CALL/ERR`, `GET_VRING_BASE`, `GET/SET_PROTOCOL_FEATURES`, `GET_QUEUE_NUM`, `SET_VRING_ENABLE`, `GET/SET_CONFIG`, `SET_BACKEND_REQ_FD`, `GET_SHMEM_CONFIG` |
| Protocol features | `MQ`, `REPLY_ACK`, `CONFIG`, `RESET_DEVICE`, `CONFIGURE_MEM_SLOTS` (256 slots); `BACKEND_REQ` and `SHMEM` only for a device with a shared memory region (the GPU) |
| Backend requests | `SHMEM_MAP` and `SHMEM_UNMAP` (the GPU's host-visible blobs), with unmaps deferred while a device stops so QEMU's `GET_VRING_BASE` can't deadlock with them |
| Guest RAM | Only the fd whose region maps guest-physical 0 is mapped, each of its regions at its own guest address (QEMU's `pc` board splits RAM at 3.5 GiB and up). Regions of other fds, such as GPU blobs and the address space, are left alone |
| Rings | Split rings, kick and call eventfds, no polling mode. Rings must start at index 0: `SET_VRING_BASE` with a non-zero base is refused |
| Interrupts | One device interrupt fans out to the call eventfds of only the queues whose used index moved |

vfio-user, as `vfio_user.rs` implements it: `VERSION`, `DMA_MAP`/`DMA_UNMAP` (RAM is the fd at
IOVA 0, mapped once), `DEVICE_GET_INFO`, `DEVICE_GET_REGION_INFO` (with the BAR's fd attached
for a mappable region), `DEVICE_GET_IRQ_INFO`, `DEVICE_SET_IRQS` (INTx only, level-triggered and
automasked, unmask re-fires while the line is up), `REGION_READ`/`REGION_WRITE` (capped at 1 MiB)
and `DEVICE_RESET`. `NO_REPLY` is honored. QEMU is told `x-no-posted-writes` because goldfish
devices are synchronous.

Each candidate covers this protocol surface. `vhost` 0.18.1 has every request and protocol
feature above, including `GET_SHMEM_CONFIG` and `SHMEM_MAP/UNMAP`. `vfio_user` 0.1.8 has every
command above and sends a region's fd with its info.

## The three options

### A. `vhost` alone: the message layer

`vhost`'s `BackendReqHandler` reads and checks each message (header, size per request, attached
fd count) and calls a `VhostUserBackendReqHandlerMut` that simee would implement over its existing
`Session`. Its `Backend` sends `SHMEM_MAP/UNMAP`. Guest memory, ring state, the kick thread and
`CallLine` stay simee's.

- **Lines removed:** the request and feature constants, `Msg`, `read_msg`, `encode`, the
  payload decoding in `handle`, `BackendChannel::request`'s framing and `serve_connection_with`'s
  reply logic. That is about 200 lines. The trait has 35 methods and none has a default, so about
  15 stubs (postcopy, inflight, log base, device state, shared objects, GPU socket) and the
  signatures add back roughly 60 to 100. The net is around 100 to 150 lines of 1250.
- **Dependencies:** `vhost`, `vm-memory` (always with `backend-mmap`) and `uuid` (`v4`,
  `fast-rng`) are new to `Cargo.lock`. `vmm-sys-util` 0.15, `bitflags`, `libc`, `rand` 0.10 and
  `chacha20` are already there. A clean debug build of the probe took 5.5 s.
- **Windows and macOS:** no effect. Both servers are `#[cfg(target_os = "linux")]` in
  `crates/emu-vmm/src/lib.rs`, so the crate would go under a Linux-only target table in
  `crates/emu-vmm/Cargo.toml`, and the `x86_64-pc-windows-msvc` and `aarch64-apple-darwin`
  builds wouldn't see it.
- **#2266's class:** not removed (see below). The bug was in the memory table's meaning, which
  stays in `Session::add_region` under this option.

### B. `vhost-user-backend`: the whole backend

`VhostUserDaemon` runs the protocol and memory and rings. It maps each memory region with
`vm-memory`'s `GuestMemoryMmap`, keeps one `virtio-queue` `Queue` per ring and runs epoll worker
threads that call `VhostUserBackend::handle_event`.

- **Lines removed:** most of `Session`, the kick forwarder and `CallLine`. That is about 600 of
  the file's 810 non-test lines, before the adapter.
- **Dependencies:** option A's, plus `vhost-user-backend`, `virtio-queue`, `virtio-bindings`
  and `arc-swap`. A clean debug build of the probe took 4.7 s. Windows and macOS are unaffected,
  as in A.
- **What it costs:** this option is what the issue rules out. emu's devices take an
  `Activation { mem: Arc<GuestRam>, queues: Vec<Option<QueueConfig>>, .. }` and walk their rings
  themselves. Under this crate they would get a `GuestMemoryAtomic<GuestMemoryMmap>` and
  `VringRwLock`s. So either every device is rewritten on `vm-memory` and `virtio-queue`, or an
  adapter maps the same fd a second time as `GuestRam` and leaves the library's queues unused.
  The adapter is a bug source of its own. The handler's `get_vring_base` answers with the
  library's `Queue::next_avail`, which never moves when emu's device consumes the ring. QEMU
  would then restore the ring at a stale index after every stop. That is the "ring restore" step
  #2266 died in. Today simee answers with the used index read from guest RAM.
- **#2266's class:** this is the only option that would have avoided the bug itself.
  `GuestMemoryMmap` maps any number of regions at any offsets, so the `pc` board's split RAM
  would have worked. It also accepts a non-zero `SET_VRING_BASE`.

### C. `vfio_user`: the vfio-user server

`vfio_user::Server` handles every command from a static region and IRQ table and calls a
six-method `ServerBackend` (region read and write, DMA map and unmap, reset, set IRQs).

- **Lines removed:** the command constants, `Msg`, `read_msg`, `reply`, `handle`,
  `send_with_fd` and the serve loop. That is about 250 lines. An adapter from simee's `Function`
  to `ServerBackend` and the static tables add back about 70. The net is around 180 of 793. The
  goldfish functions and `IntxLine` stay as they are.
- **Dependencies:** `vfio_user`, `vfio-bindings` (pinned `=0.7.0`), `enumn` and `vm-memory` are
  new to `Cargo.lock`. `serde`, `serde_json`, `thiserror` 2, `log` and `vmm-sys-util` are already
  there. A clean debug build of the probe took 6.0 s. Windows and macOS are unaffected, as in A.
- **Maturity:** the server side is younger than the code it would replace. Read from
  `src/lib.rs` at 0.1.8:
  - `Server::run` reads each header with a single `recvmsg` and doesn't check it got all 16
    bytes. simee loops until the header is complete.
  - `REGION_READ` allocates `count` bytes straight from the message, up to 4 GiB. simee refuses
    anything over 1 MiB with `EINVAL`.
  - The client's capability string goes through `CString::from_vec_with_nul(..).unwrap()`. A
    version message without a trailing NUL panics the server thread.
  - An unknown command returns before its payload is read, and the loop carries on. The next
    message is then parsed from the middle of the old one.
  - A region's fd is a `RawFd` in `ServerRegion`, so its lifetime is unchecked.

  `Server::run` also serves one connection and returns, so simee's reconnect loop would stay.
  The crate is at 0.1 with a release about every month.

## Would #2266's class of bug go away?

#2266's investigation (its comments, and the test
`ram_split_around_a_hole_at_two_offsets_of_one_fd_is_mapped_at_its_guest_addresses`) traced the
abort to simee's own refusal, not to framing. With 4096 MB the `pc` board maps guest RAM from two
offsets of one memfd. `add_region` refused that and dropped the connection. QEMU then failed
`GET_VRING_BASE` on the closed socket ("ring restore failed: -22", "Failed to set msg fds") and
hit its own `memory_region_del_eventfd` assertion while it tore the device down. #2346 fixed the
mapping.

So the class is "the backend's model of a setup is narrower than what QEMU sends, and a refusal
ends the connection". In detail:

- **Option A doesn't touch it.** The framing was never the problem. `vhost`'s handler also ends
  the connection after a refused request: the handler nacks, `handle_request` returns the error,
  and `vhost-user-backend`'s loop stops on it.
- **Option B removes the memory and ring-base cases**, at the price of the adapter's stale
  `next_avail`, a new member of the same class.
- **Option C is vfio-user only.** #2266 didn't involve it.

Two cheaper changes go after the class directly, and neither needs a dependency:

1. **Exercise the configurations QEMU really sends.** The software-mode workflow
   (`.github/workflows/software-mode.yml`, gone since) boots one AVD under QEMU. A cell at 4096 MB or more
   would have caught #2266 before the bench matrix did. The unit tests already replay QEMU's
   message sequences, and each new layout found in the field should get one, as #2346's did.
   Fuzzing `read_msg` and `handle` for both servers belongs with
   [#2283](https://github.com/auto-mobile-oss/simee/issues/2283).
2. **Keep the remaining narrow spots in view.** The non-zero `SET_VRING_BASE` refusal is the next
   one QEMU could reach. Stopping and continuing the VM, or a snapshot under software mode, would
   send a ring's saved index. A refusal there should say so, as it does now, and the stop path
   should be tested against a real QEMU before snapshots are offered in software mode.

Answering a refused request with a nack and staying connected, instead of closing, might turn
QEMU's abort into a device error. That wasn't tried against QEMU, so it isn't recommended here.

## Summary

| | A. `vhost` | B. `vhost-user-backend` | C. `vfio_user` |
| --- | --- | --- | --- |
| Covers simee's protocol use | yes | yes | yes |
| Non-test lines removed (net, estimated) | 100–150 of ~810 | ~600 of ~810, before an adapter | ~180 of ~620 |
| New crates in `Cargo.lock` | 3 | 7 | 4 |
| Clean debug build of the probe | 5.5 s | 4.7 s | 6.0 s |
| Windows / macOS build | unaffected (Linux-only target table) | unaffected | unaffected |
| Keeps emu's virtqueue, bus, guest memory | yes | no (or a double mapping and a stale ring index) | yes |
| Removes #2266's class | no | partly, adds a new case | not applicable |
| Verdict | no-go | no-go | no-go |

Option A is the only one that fits the constraints. What it buys is about 150 lines of framing
that unit tests already cover and that #2283 will fuzz. That isn't worth a 35-method trait
implementation and three new crates. Option B would have prevented #2266, but it needs exactly
the memory and queue model the issue keeps out. Option C's server is less defensive than simee's.

## When to look again

- Software mode needs ring resume, inflight tracking, dirty logging or postcopy (snapshots or
  migration under QEMU). `vhost-user-backend` implements these, and simee's server refuses them.
- emu adopts `vm-memory` for guest memory for other reasons. Option B then costs no adapter.
- `vfio_user` reaches a release whose server bounds its reads and doesn't panic on its input.
  Then compare it with simee's server again.
