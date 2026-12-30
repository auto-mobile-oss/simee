# crates/sim-debug: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

host-side introspection (no FFI): the device's process tree and sockets from libproc data the caller reads (`sim_coresim::procs`) and passes in, traffic (`nettop`), containers and files (confined to the device data dir, symlinks resolved), crash reports.

- `net.rs` (open sockets per process and bytes transferred, from libproc data the caller passes in, in `lsof -nP -i -F` shape)
- `process.rs` (the device's process tree from libproc records the caller passes in, in the rows `ps -Ao pid=,ppid=,pcpu=,rss=,etime=,comm=` printed)
- `storage.rs` (the device's filesystem: app containers, sizes, files, preferences and crash reports, every path confined to the device's data directory)


