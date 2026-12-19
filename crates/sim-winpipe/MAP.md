# crates/sim-winpipe: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

Windows only, the `unsafe` behind the pipe transport: `current_user_sid`, `server_user_sid` and `owner_sid` (the account behind a token, behind a pipe's server, and owning a pipe), `connect` (a pipe's client end at `SECURITY_IDENTIFICATION`), `dacl` (a pipe's access list from its handle) and `path_dacl` (a file's or directory's, by path), `create_dir_with_sddl` (a directory made with its own access list: unix's 0700 as `sim_core::hostfs::PRIVATE_DIR_SDDL`, used by `emu_avd::private::private_dir` and `sim-api`'s `private_state_dir`), `ctrl_break` (Ctrl+Break to a child started with `CREATE_NEW_PROCESS_GROUP`, how `sim-android` asks it to stop), `Job` (a child and what it starts in a Job Object, killed whole: `sim-api`'s `procgroup`, the Windows side of a unix process group).

- `pipe.rs` (the safe `Stream` and `Listener` over interprocess's named pipes, owner-only, with `Stream::shutdown` on `cancel_io`; `sim-api`'s `transport.rs` and `emu_avd::display_link` use it).



<!-- mek trial: main pipeline, do not merge -->
