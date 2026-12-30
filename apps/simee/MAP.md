# apps/simee: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

CLI: argument parsing and output formatting over `sim-api`'s methods (`record_cli.rs`: `record`, `recordings` and `recording`, the foreground `record start` being the owner of its take); `tests/e2e.rs` runs against a booted iOS device when `SIMEE_E2E_UDID` is set, `tests/e2e_android.rs` against a running AVD when `SIMEE_E2E_AVD` is, both checking the read-only methods' real replies against their output schemas (`tests/replies`, #5971); `tests/parity_backend.rs` is the two-backend parity harness (#2428): a method run with `backend` native then stock in process, results compared (`--ignored` on a device named by `SIMEE_E2E_AVD` or `SIMEE_E2E_UDID`); `tests/project_xcode.rs` checks that a project's `.xcode-version` selects the Xcode of the command run there and of the project `build_app` builds (fake Xcodes, macOS only); `tests/mcp.rs` runs `simee mcp` as a subprocess against a fake emulator.

- `a11y_cli.rs` (`simee a11y` (#671) over `a11y_tree` and `a11y_element`, and `audit` (#672) over `a11y_audit`)
- `android_test_cli.rs` (`simee android-test`, #5475: the `android_test` method's flags, `host-test`'s report and a line per device; exits non-zero unless every test passed)
- `autostart.rs` (`SIMEE_AUTOSTART` (#116): starting `simee serve` when a command finds no server, under a lock and one deadline)
- `build_app_cli.rs` (`simee build-app`, #4784: the `build_app` method's flags; prints the artifact's path alone, a failed build's errors on stderr)
- `cmd_parts.rs` (`split_subcommands!`: the `Cmd` enum with a clap parser function per command, so a debug build's stack need does not grow with the number of commands; a test parses in a 2 MiB thread)
- `create_cli.rs` (`simee create --install` and `--boot`, #2374: Android asks once for the missing system image and repeats `create` with `confirm`; an iOS create that lacks a runtime runs `tooling setup` for its OS, then creates again)
- `desktop_cli.rs` (`simee ui`, `desktop` a hidden alias, #2082: runs the desktop beside simee, in its package's prefix, in Applications on macOS (noting another version) or fetched into the state directory, else downloads the release's build with the host's curl through the tooling policy's download class, checks its SHA-256, unpacks it with tar in a temporary folder and renames it into place, a concurrent fetch's copy winning; launches it detached)
- `doctor.rs` (`simee doctor`: the `doctor` method's report as text, and `--fix` for the fixes that need no sudo or Apple ID)
- `fast_args.rs` (#3017: the hot automation commands, `screenshot`, `tap`, `swipe`, `button`, `type`, `key`, `open-url`, `launch` and `terminate`, in their plain positional form parsed without building clap's whole tree, the same `Cli` clap gives; anything else goes to clap)
- `generic_cli.rs` (#4204: every API method without a subcommand of its own, by its hyphenated name with its parameters as typed flags; `simee <method> --help`; a test names the methods no CLI name reaches)
- `host_cli.rs` (`--config` of `serve` and `mcp` and `simee config check|apply`, #4280: the host config under the flags and environment (re-running simee with the variables it sets), its pools and ceilings applied at the start, at SIGHUP and while something is left, only what an earlier apply made ever removed)
- `host_app_cli.rs` (`simee host-app`, #4487: the `host_app` method's flags and steps file, a line per step with what the screen says and what stood in, exit status by the steps)
- `host_test_cli.rs` (`simee host-test`, #4486: the `host_test` method's flags, a line per test that didn't pass and `am instrument`'s summary, exit non-zero unless every test ran and passed)
- `license_cli.rs` (the Android SDK license, #3029: a `needs_license` reply is shown, asked once on a terminal and repeated with `accept_android_sdk_license`, or refused naming `--accept-android-sdk-license`; `--yes` accepts no license)
- `mcp_install.rs` (`simee mcp install <client>` and `simee mcp config <client>`: the stdio entry merged into (or printed for) each client's config file)
- `log_cli.rs` (`--log-format`, `--log-sink`, `--log-level` and `--log-dir` of `simee serve` and `simee mcp`, #4242: resolved with `SIMEE_LOG_*` and installed as the process logger)
- `mcp_safety.rs` (`simee mcp`'s safety flags that become a `Policy` and an audit log, and `simee mcp-audit` reading it back (docs/mcp-safety.md))
- `memory_cli.rs` (`simee memory-watch`, #3085: `memory_sample` on a fixed interval, one JSON line per sample with each simulator's footprint now and its peak so far, until `--count` or Ctrl+C)
- `namespace.rs` (`SIMEE_NAMESPACE` / `--namespace`, #4243: reads the name from the flags or environment, claims the namespace's console-port block as a file, runs the command again with the derived environment, and the shared-server guard; the derivation is `sim-core`'s `namespace.rs`)
- `observe_cli.rs` (`simee observe` and `simee watch`, #2121, and `simee act`, `global-action` and `hit-test`, #2115: the UI reader's observe frame as one JSON line, and the `watch` cursor long poll as JSON lines, the whole frame then each diff, until the feed ends or `--count`; `simee observe-stop`, #2173: stops the reader and gives UiAutomation back; `simee screen-reader`, #673: TalkBack or VoiceOver on, off and moved)
- `perf_cli.rs` (`simee perf ...` over the `perf_*` methods, including `perf check`, the CI gate (#670))
- `prefs_cli.rs` (`simee prefs` (#180) over the `prefs_*` methods: read, `--write`, `--delete`, `--stores` and `--follow`)
- `service_cli.rs` (`simee service install|uninstall`, #4280: the launchd or systemd unit written and started, `--dry-run` and `--root`; refused without the rights, never through sudo)
- `storage_cli.rs` (`simee storage`, `reclaim` and `storage-mark` (#1495) over the `storage`, `reclaim` and `storage_mark` methods)
- `stream_cli.rs` (`simee stream ...` (#266): start, inspect, keep alive and stop device streams over the `stream_*` methods, always via a running server)
- `text_out.rs` (#4204: text for `connectivity`, `display-profile`, `screen-lock` and `hit-test` (`--json` keeps the result), and one-line summaries for the methods that answer nothing (`kill`, `write`, `rm`, `clear_container`, `ca_debug`, `reset_keychain`, `select`, `type`); pure)
- `tooling_cli.rs` (`simee tooling ...` (#834) over the `tooling_*` methods: list, check, setup, install, stage, apply, cleanup)
- `trace_cli.rs` (`simee trace ...`, #668: `record` runs `trace` in this process, `start`, `stop` and `list` go to a running server; `--open` opens the record)
