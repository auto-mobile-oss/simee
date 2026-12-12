# simee end-to-end report (20261211T085016Z)

simee 0.4.0 built at `20d298243` (harness: 730c6c1f2 with this PR's harness, uncommitted), arm64 Darwin 26.6.2, mode full, 650 s.

A curated report (kept reports carry a note on what was edited by hand). The first report: a `--profile dist` build of main at 20d298243 (release.yml's build, ad-hoc signed, with the iOS camera shim beside it). `cert_remove`'s three rows were verified after this run with a fixture fix (the CA's `sha256` is the fingerprint) and pass in the baseline. The five failures are #3188.
- ios: `simee-e2e-085016` (com.apple.CoreSimulator.SimRuntime.iOS-27-2), booted in 33767 ms
- android: `simee_e2e_085016` (system image 36), booted in 12004 ms

| Front | Platform | Backend | Pass | Fail | Skip |
| --- | --- | --- | ---: | ---: | ---: |
| api | android | - | 209 | 1 | 18 |
| api | android | native | 48 | 0 | 10 |
| api | android | stock | 57 | 0 | 1 |
| api | ios | - | 209 | 0 | 20 |
| api | ios | native | 25 | 1 | 1 |
| api | ios | stock | 14 | 1 | 12 |
| cli | android | - | 49 | 0 | 0 |
| cli | host | - | 4 | 0 | 0 |
| cli | ios | - | 37 | 1 | 0 |
| desk | host | - | 1 | 0 | 1 |
| mcp | android | - | 14 | 0 | 0 |
| mcp | android | native | 14 | 0 | 0 |
| mcp | android | stock | 14 | 0 | 0 |
| mcp | host | - | 4 | 0 | 0 |
| mcp | ios | - | 17 | 0 | 0 |
| mcp | ios | native | 8 | 1 | 0 |
| mcp | ios | stock | 7 | 0 | 0 |

Regressions against the baseline: 0. Lost coverage (passed before, skipped now): 0.

## Every row

| Front | Platform | Method | Backend | Result | ms | Error or note |
| --- | --- | --- | --- | --- | ---: | --- |
| api | android | `a11y_element` | - | pass | 2085 |  |
| api | ios | `a11y_element` | native | pass | 64 |  |
| api | ios | `a11y_element` | stock | pass | 175 |  |
| api | android | `a11y_tree` | - | pass | 2085 |  |
| api | ios | `a11y_tree` | native | pass | 72 |  |
| api | ios | `a11y_tree` | stock | pass | 298 |  |
| api | android | `a11y_tree#while_observing` | - | fail | 153 | uiautomator couldn't dump the screen (the dump has no <hierarchy>: uiautomator printed something else) |
| api | ios | `a11y_tree#while_observing` | native | pass | 69 |  |
| api | ios | `a11y_tree#while_observing` | stock | pass | 108 |  |
| api | android | `accessibility` | - | pass | 425 |  |
| api | ios | `accessibility` | - | pass | 1 |  |
| api | android | `accessibility_reset` | - | pass | 407 |  |
| api | ios | `accessibility_reset` | - | pass | 1 |  |
| api | android | `act` | native | pass | 5 |  |
| api | android | `act` | stock | pass | 2303 |  |
| api | ios | `act` | native | pass | 271 |  |
| api | ios | `act` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `add_files` | native | pass | 50 |  |
| api | android | `add_files` | stock | pass | 2054 |  |
| api | ios | `add_files` | native | pass | 23 |  |
| api | ios | `add_files` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `add_media` | - | pass | 1936 |  |
| api | ios | `add_media` | - | pass | 303 |  |
| api | android | `admission_check` | - | pass | 62 |  |
| api | ios | `admission_check` | - | pass | 48 |  |
| api | android | `alarms` | native | skip | 0 | help: no native path on android yet |
| api | android | `alarms` | stock | pass | 189 |  |
| api | android | `app_compat` | native | pass | 46 |  |
| api | android | `app_compat` | stock | pass | 89 |  |
| api | android | `app_export` | - | pass | 870 |  |
| api | ios | `app_export` | - | pass | 13 |  |
| api | android | `app_import` | - | pass | 607 |  |
| api | ios | `app_import` | - | pass | 158 |  |
| api | android | `app_info` | native | pass | 265 |  |
| api | android | `app_info` | stock | pass | 410 |  |
| api | ios | `app_info` | native | fail | 1 | `com.apple.Preferences` has no bundle container on this device (not installed, or a system app) |
| api | ios | `app_info` | stock | pass | 173 |  |
| api | android | `app_links` | native | pass | 27 | expected error: DomainVerificationManager: com.android.settings declares no web domains: it has no app links |
| api | android | `app_links` | stock | pass | 19 | expected error: pm get-app-links printed nothing |
| api | ios | `app_links` | native | pass | 3 |  |
| api | ios | `app_links` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `app_ops` | native | pass | 19 |  |
| api | android | `app_ops` | stock | pass | 99 |  |
| api | android | `app_ops#set` | native | pass | 4 |  |
| api | android | `app_ops#set` | stock | pass | 78 |  |
| api | android | `app_state` | native | pass | 27 |  |
| api | android | `app_state` | stock | pass | 57 |  |
| api | ios | `app_state` | native | pass | 2913 |  |
| api | ios | `app_state` | stock | pass | 993 |  |
| api | android | `appearance` | - | pass | 49 |  |
| api | ios | `appearance` | - | pass | 2 |  |
| api | android | `apps` | - | pass | 16 |  |
| api | ios | `apps` | - | pass | 13 |  |
| api | android | `audio_capture_start` | - | pass | 6 |  |
| api | ios | `audio_capture_start` | - | pass | 90 |  |
| api | android | `audio_capture_stop` | - | pass | 26 |  |
| api | ios | `audio_capture_stop` | - | pass | 6 |  |
| api | android | `audio_event` | - | pass | 7 |  |
| api | android | `audio_mute` | - | pass | 53 |  |
| api | ios | `audio_mute` | - | pass | 81 |  |
| api | ios | `audio_route` | - | pass | 1 |  |
| api | android | `audio_state` | - | pass | 18 |  |
| api | ios | `audio_state` | - | pass | 95 |  |
| api | android | `audio_transcribe` | - | skip | 18 | environment: audio_transcribe: this simee has no speech engine; build it with `cargo build -p simee --features transcribe` (Whisper tiny.en on candle; the model is fetched on first use) |
| api | ios | `audio_transcribe` | - | skip | 0 | environment: audio_transcribe: this simee has no speech engine; build it with `cargo build -p simee --features transcribe` (Whisper tiny.en on candle; the model is fetched on first use) |
| api | android | `audio_volume` | - | pass | 40 |  |
| api | ios | `audio_volume` | - | pass | 0 |  |
| api | android | `audio_wait` | - | pass | 576 |  |
| api | ios | `audio_wait` | - | pass | 1076 |  |
| api | android | `background_app` | native | pass | 107 |  |
| api | android | `background_app` | stock | pass | 232 |  |
| api | ios | `background_app` | native | pass | 5261 |  |
| api | ios | `background_app` | stock | skip | 0 | help: no stock path on ios yet |
| api | ios | `backlight` | - | pass | 0 |  |
| api | android | `battery` | - | pass | 1 |  |
| api | android | `biometric` | - | pass | 1 |  |
| api | ios | `biometric` | - | pass | 0 |  |
| api | android | `boot` | - | pass | 4144 |  |
| api | ios | `boot` | - | pass | 21471 |  |
| api | android | `boot#first` | - | pass | 12004 |  |
| api | ios | `boot#first` | - | pass | 33767 |  |
| api | android | `boot_many` | - | pass | 156 |  |
| api | ios | `boot_many` | - | pass | 116249 |  |
| api | android | `button` | native | pass | 11 |  |
| api | android | `button` | stock | pass | 18 |  |
| api | ios | `button` | - | pass | 12 |  |
| api | ios | `ca_debug` | - | pass | 0 |  |
| api | ios | `ca_debug_state` | - | pass | 1 |  |
| api | android | `camera_link` | - | pass | 6 |  |
| api | ios | `camera_link` | - | pass | 208 |  |
| api | android | `camera_links` | - | pass | 1 |  |
| api | ios | `camera_links` | - | pass | 1 |  |
| api | android | `camera_sources` | - | pass | 76 |  |
| api | ios | `camera_sources` | - | pass | 22 |  |
| api | android | `camera_unlink` | - | pass | 7 |  |
| api | ios | `camera_unlink` | - | pass | 17 |  |
| api | android | `car_start` | - | skip | 0 | Android Auto's head unit needs an image with the car app host (a phone with Android Auto installed) |
| api | android | `car_stop` | - | skip | 0 | pairs with car_start |
| api | ios | `carplay` | - | skip | 0 | a CarPlay display: covered by docs/ios-versions.md's matrix (scripts/ios-matrix.sh), not this harness |
| api | android | `cellular` | - | pass | 1 |  |
| api | android | `cert_install` | - | pass | 514 |  |
| api | ios | `cert_install` | - | pass | 226 |  |
| api | android | `cert_remove` | - | skip | 0 | needs ca_fp, which an earlier call didn't give |
| api | ios | `cert_remove` | native | skip | 0 | needs ca_fp, which an earlier call didn't give |
| api | ios | `cert_remove` | stock | skip | 0 | needs ca_fp, which an earlier call didn't give |
| api | android | `certs` | - | pass | 543 |  |
| api | ios | `certs` | native | pass | 4 |  |
| api | ios | `certs` | stock | pass | 18 |  |
| api | android | `clear_container` | - | pass | 36 |  |
| api | ios | `clear_container` | - | pass | 0 |  |
| api | android | `clear_status_bar` | - | pass | 12 |  |
| api | ios | `clear_status_bar` | - | pass | 1 |  |
| api | android | `clipboard_get` | - | pass | 21 |  |
| api | ios | `clipboard_get` | - | pass | 147 |  |
| api | android | `clipboard_set` | - | pass | 7 |  |
| api | ios | `clipboard_set` | - | pass | 346 |  |
| api | android | `clock` | native | pass | 33 |  |
| api | android | `clock` | stock | pass | 82 |  |
| api | android | `clock#set` | native | pass | 12 |  |
| api | android | `clock#set` | stock | pass | 152 |  |
| api | android | `clone` | - | pass | 18 |  |
| api | ios | `clone` | - | pass | 4921 |  |
| api | android | `connections` | - | pass | 91 |  |
| api | ios | `connections` | - | pass | 3 |  |
| api | android | `connectivity` | native | pass | 195 |  |
| api | android | `connectivity` | stock | pass | 541 |  |
| api | android | `connectivity#set` | native | pass | 161 |  |
| api | android | `connectivity#set` | stock | pass | 248 |  |
| api | android | `console` | - | pass | 1 |  |
| api | android | `containers` | - | pass | 24 |  |
| api | ios | `containers` | native | pass | 26 |  |
| api | ios | `containers` | stock | pass | 2112 |  |
| api | android | `content` | native | pass | 19 |  |
| api | android | `content` | stock | pass | 927 |  |
| api | android | `content_size` | - | pass | 47 |  |
| api | ios | `content_size` | - | pass | 2 |  |
| api | android | `contrast_check` | - | pass | 43 |  |
| api | ios | `contrast_check` | - | pass | 46 |  |
| api | android | `crash_app` | native | pass | 361 |  |
| api | android | `crash_app` | stock | pass | 503 |  |
| api | ios | `crash_app` | native | pass | 10075 |  |
| api | ios | `crash_app` | stock | fail | 1414 | can't tell whether dev.simee.ondevice.placeholder is in front: the foreground read named no app |
| api | android | `crash_reports` | - | pass | 156 |  |
| api | ios | `crash_reports` | - | pass | 30 |  |
| api | android | `create` | - | pass | 4 |  |
| api | ios | `create` | - | pass | 100 |  |
| api | android | `db_exec` | - | pass | 65 |  |
| api | ios | `db_exec` | - | skip | 0 | needs db_path, which an earlier call didn't give |
| api | android | `db_list` | - | pass | 50 |  |
| api | ios | `db_list` | - | pass | 2 |  |
| api | android | `db_query` | - | pass | 43 |  |
| api | ios | `db_query` | - | skip | 0 | needs db_path, which an earlier call didn't give |
| api | android | `db_tables` | - | pass | 48 |  |
| api | ios | `db_tables` | - | skip | 0 | needs db_path, which an earlier call didn't give |
| api | ios | `defaults_read` | - | pass | 1 |  |
| api | ios | `defaults_write` | - | pass | 1 |  |
| api | android | `delete` | - | pass | 17 |  |
| api | ios | `delete` | - | pass | 79 |  |
| api | android | `device_finish` | - | pass | 0 |  |
| api | ios | `device_finish` | - | pass | 29 |  |
| api | android | `device_finish#set` | - | pass | 0 |  |
| api | ios | `device_finish#set` | - | pass | 18 |  |
| api | android | `device_lease` | - | pass | 0 |  |
| api | ios | `device_lease` | - | pass | 1 |  |
| api | android | `device_lease#acquire` | - | pass | 6 |  |
| api | ios | `device_lease#acquire` | - | pass | 0 |  |
| api | android | `device_types` | - | pass | 1 |  |
| api | ios | `device_types` | - | pass | 2 |  |
| api | android | `devices` | - | pass | 5 |  |
| api | ios | `devices` | - | pass | 884 |  |
| api | android | `devices_usage` | - | pass | 129 |  |
| api | ios | `devices_usage` | - | pass | 127 |  |
| api | android | `display_density` | - | pass | 115 |  |
| api | android | `display_profile` | native | skip | 0 | help: no native path on android yet |
| api | android | `display_profile` | stock | pass | 200 |  |
| api | android | `display_profile#set` | native | skip | 0 | help: no native path on android yet |
| api | android | `display_profile#set` | stock | pass | 119 |  |
| api | android | `doctor` | - | pass | 868 |  |
| api | ios | `doctor` | - | pass | 1297 |  |
| api | android | `drag_and_drop` | - | pass | 1311 |  |
| api | ios | `drag_and_drop` | - | pass | 1306 |  |
| api | android | `drag_path` | - | pass | 407 |  |
| api | ios | `drag_path` | - | pass | 403 |  |
| api | android | `du` | - | pass | 39 |  |
| api | ios | `du` | - | pass | 468 |  |
| api | ios | `dynamic_island` | - | pass | 111 |  |
| api | android | `environment` | - | pass | 0 |  |
| api | ios | `environment` | - | pass | 2 |  |
| api | android | `environment#set` | - | pass | 4 |  |
| api | ios | `environment#set` | - | pass | 0 |  |
| api | android | `erase` | - | pass | 114 |  |
| api | ios | `erase` | - | pass | 80 |  |
| api | android | `exec` | - | pass | 21 |  |
| api | ios | `exec` | - | pass | 47 |  |
| api | android | `export` | - | pass | 9597 |  |
| api | ios | `export` | - | pass | 8660 |  |
| api | android | `farm_ceiling` | - | pass | 7 |  |
| api | ios | `farm_ceiling` | - | pass | 0 |  |
| api | android | `farm_status` | - | pass | 112 |  |
| api | ios | `farm_status` | - | pass | 102 |  |
| api | android | `fault` | - | pass | 148 |  |
| api | android | `fault_state` | - | pass | 75 |  |
| api | android | `fold` | - | skip | 0 | a foldable's hinge: the harness device is a phone (iPhone 17, a phone AVD) |
| api | ios | `fold` | - | skip | 0 | a foldable's hinge: the harness device is a phone (iPhone 17, a phone AVD) |
| api | android | `foreground` | native | pass | 54 |  |
| api | android | `foreground` | stock | pass | 57 |  |
| api | ios | `foreground` | native | pass | 75 |  |
| api | ios | `foreground` | stock | pass | 516 |  |
| api | android | `form_factors` | - | pass | 1 |  |
| api | ios | `form_factors` | - | pass | 1 |  |
| api | android | `frame_stats` | - | pass | 36 |  |
| api | ios | `frame_stats` | - | skip | 2023 | environment: no Core Animation commits from com.apple.Preferences in the last 2 s: the app isn't drawing, or the stream has run only 2.0 s |
| api | android | `frame_stats#app` | - | pass | 16 |  |
| api | ios | `frame_stats#app` | - | skip | 2 | environment: no Core Animation commits from com.apple.Preferences in the last 3 s: the app isn't drawing, or the stream has run only 115.2 s |
| api | android | `frames` | - | pass | 1 |  |
| api | ios | `frames` | - | pass | 1018 |  |
| api | android | `getprop` | native | pass | 15 |  |
| api | android | `getprop` | stock | pass | 41 |  |
| api | android | `global_action` | - | pass | 217 |  |
| api | ios | `global_action` | - | pass | 17 |  |
| api | ios | `golden_ensure` | - | skip | 0 | builds a golden simulator (a boot and settle of its own, minutes) shared by every lane on the host |
| api | ios | `golden_list` | - | pass | 1 |  |
| api | ios | `hang_watch` | - | pass | 2 |  |
| api | android | `haptics` | native | pass | 39 |  |
| api | android | `haptics` | stock | pass | 75 |  |
| api | android | `hardware_keyboard` | - | pass | 10 |  |
| api | ios | `hardware_keyboard` | - | pass | 0 |  |
| api | android | `help` | - | pass | 32 |  |
| api | ios | `help` | - | pass | 321 |  |
| api | android | `highlight` | native | pass | 0 |  |
| api | android | `highlight` | stock | skip | 0 | help: no stock path on android yet |
| api | ios | `highlight` | native | pass | 0 |  |
| api | ios | `highlight` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `hit_test` | - | pass | 272 |  |
| api | ios | `hit_test` | - | pass | 114 |  |
| api | android | `host` | - | pass | 0 |  |
| api | ios | `host` | - | pass | 3 |  |
| api | android | `identity` | - | pass | 0 |  |
| api | ios | `identity` | - | pass | 11 |  |
| api | android | `ime` | native | pass | 12 |  |
| api | android | `ime` | stock | pass | 74 |  |
| api | android | `ime_action` | native | pass | 41 | expected error: no software keyboard is shown, so no text field is being edited: focus one (tap it) first |
| api | android | `ime_action` | stock | pass | 178 | expected error: no software keyboard is shown, so no text field is being edited: focus one (tap it) first |
| api | ios | `ime_action` | native | pass | 84 | expected error: no software keyboard is shown, so no text field is being edited: focus one (tap it) first (if a hide or a HID Return ran earlier, the simulator is in hardware-keyboard mode and keeps the software keyboard down: `hardware_key |
| api | ios | `ime_action` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `import` | - | pass | 7593 |  |
| api | ios | `import` | - | pass | 8271 |  |
| api | android | `increase_contrast` | - | pass | 37 |  |
| api | ios | `increase_contrast` | - | pass | 3 |  |
| api | android | `info` | - | pass | 5 |  |
| api | ios | `info` | - | pass | 4 |  |
| api | android | `inspect_ca` | - | pass | 2 |  |
| api | ios | `inspect_ca` | - | pass | 1 |  |
| api | android | `install` | native | pass | 3429 |  |
| api | android | `install` | stock | pass | 1319 |  |
| api | ios | `install` | - | pass | 10467 |  |
| api | android | `intent` | native | pass | 4 |  |
| api | android | `intent` | stock | pass | 16 |  |
| api | android | `jobs` | native | skip | 0 | help: no native path on android yet |
| api | android | `jobs` | stock | pass | 218 |  |
| api | android | `key` | native | pass | 33 |  |
| api | android | `key` | stock | pass | 13 |  |
| api | ios | `key` | - | pass | 7 |  |
| api | android | `keyboard` | native | pass | 84 |  |
| api | android | `keyboard` | stock | pass | 7388 |  |
| api | ios | `keyboard` | native | pass | 740 |  |
| api | ios | `keyboard` | stock | skip | 0 | help: no stock path on ios yet |
| api | ios | `keyboard_language` | - | pass | 53 |  |
| api | ios | `keyboard_layout` | - | pass | 1 |  |
| api | android | `kill` | - | pass | 24 |  |
| api | ios | `kill` | - | pass | 3 |  |
| api | android | `launch` | native | pass | 1408 |  |
| api | android | `launch` | stock | pass | 1245 |  |
| api | ios | `launch` | - | pass | 476 |  |
| api | android | `launch#again` | native | pass | 177 |  |
| api | android | `launch#again` | stock | pass | 189 |  |
| api | ios | `launch#again` | - | pass | 567 |  |
| api | android | `launch#fixture` | native | pass | 1611 |  |
| api | android | `launch#fixture` | stock | pass | 1753 |  |
| api | ios | `launch#fixture` | - | pass | 3551 |  |
| api | android | `launch#relaunch` | native | pass | 198 |  |
| api | android | `launch#relaunch` | stock | pass | 202 |  |
| api | ios | `launch#relaunch` | - | pass | 1982 |  |
| api | android | `link` | - | skip | 0 | needs a second device of a companion form factor (a watch, a car unit): scripts/automobile-farm.sh and the link tests cover it |
| api | ios | `link` | - | skip | 0 | needs a second device of a companion form factor (a watch, a car unit): scripts/automobile-farm.sh and the link tests cover it |
| api | android | `link_status` | - | pass | 4 | expected error: simee_e2e_085016 is in no link |
| api | ios | `link_status` | - | pass | 3 | expected error: simee-e2e-085016 is in no link |
| api | android | `links` | - | pass | 3 |  |
| api | ios | `links` | - | pass | 21 |  |
| api | android | `locale` | - | pass | 58 |  |
| api | ios | `locale` | - | pass | 1 |  |
| api | android | `location` | - | pass | 1 |  |
| api | ios | `location` | - | pass | 1 |  |
| api | android | `location_route` | - | pass | 1 |  |
| api | ios | `location_route` | - | pass | 1 |  |
| api | android | `logs` | native | pass | 161 |  |
| api | android | `logs` | stock | pass | 48 |  |
| api | ios | `logs` | native | pass | 11800 |  |
| api | ios | `logs` | stock | pass | 25058 |  |
| api | android | `ls` | - | pass | 36 |  |
| api | ios | `ls` | - | pass | 0 |  |
| api | android | `mem_alloc_sites` | - | skip | 1079 | environment: mem_alloc_sites on pid 6715: not a native heap dump (it starts `Native heap dump not available. To enable, run these commands (requires root):`). Android records allocation stacks only for an app started with malloc_debug backt |
| api | android | `mem_artifact` | - | pass | 6 |  |
| api | ios | `mem_artifact` | - | pass | 0 |  |
| api | android | `mem_artifact_delete` | - | pass | 20 |  |
| api | ios | `mem_artifact_delete` | - | pass | 6 |  |
| api | android | `mem_artifacts` | - | pass | 0 |  |
| api | ios | `mem_artifacts` | - | pass | 0 |  |
| api | android | `mem_heap` | - | pass | 2103 |  |
| api | ios | `mem_heap` | - | pass | 6282 |  |
| api | ios | `mem_history` | - | pass | 434 | expected error: pid 13458 has no allocation stacks: launch the app with `malloc_stack_logging: true` and `restart: true` (the default; a running app keeps its old environment), then ask again |
| api | android | `mem_leaks` | - | pass | 1001 |  |
| api | ios | `mem_leaks` | - | pass | 4201 |  |
| api | android | `mem_meminfo` | - | pass | 82 |  |
| api | android | `mem_vmmap` | - | pass | 80 |  |
| api | ios | `mem_vmmap` | - | pass | 1092 |  |
| api | android | `memory` | - | pass | 45 |  |
| api | ios | `memory_sample` | - | pass | 13 |  |
| api | android | `memory_warning` | - | pass | 11 |  |
| api | ios | `memory_warning` | - | pass | 9 |  |
| api | android | `method_trace` | - | pass | 2090 |  |
| api | ios | `mic_source` | - | pass | 7 |  |
| api | android | `motion_trace` | - | pass | 504 |  |
| api | android | `multi_touch` | - | pass | 51 |  |
| api | ios | `multi_touch` | - | pass | 57 |  |
| api | android | `network_breakpoints` | - | pass | 0 |  |
| api | ios | `network_breakpoints` | - | pass | 0 |  |
| api | android | `network_clear` | - | pass | 5970 |  |
| api | ios | `network_clear` | - | pass | 399 |  |
| api | ios | `network_env` | - | pass | 14 |  |
| api | android | `network_flows` | - | pass | 0 |  |
| api | ios | `network_flows` | - | pass | 0 |  |
| api | android | `network_har` | - | pass | 13 |  |
| api | ios | `network_har` | - | pass | 6 |  |
| api | android | `network_inspect` | - | pass | 3052 |  |
| api | ios | `network_inspect` | - | pass | 310 |  |
| api | android | `network_inspect#off` | - | pass | 12 |  |
| api | ios | `network_inspect#off` | - | pass | 1 |  |
| api | android | `network_mock` | - | pass | 38 |  |
| api | ios | `network_mock` | - | pass | 6 |  |
| api | android | `network_mocks` | - | pass | 1 |  |
| api | ios | `network_mocks` | - | pass | 0 |  |
| api | android | `network_paused` | - | pass | 0 |  |
| api | ios | `network_paused` | - | pass | 0 |  |
| api | android | `network_release` | - | pass | 0 | expected error: nothing is held as `e2e-none`: it was released, or timed out (network_paused lists what is held) |
| api | ios | `network_release` | - | pass | 0 | expected error: nothing is held as `e2e-none`: it was released, or timed out (network_paused lists what is held) |
| api | android | `network_replay` | - | pass | 0 | expected error: no flow 0 in the device's log (it keeps the newest 500; network_flows lists them) |
| api | ios | `network_replay` | - | pass | 0 | expected error: no flow 0 in the device's log (it keeps the newest 500; network_flows lists them) |
| api | android | `network_shape` | - | pass | 11 |  |
| api | ios | `network_shape` | - | pass | 177 |  |
| api | android | `network_state` | - | pass | 13 |  |
| api | ios | `network_state` | - | pass | 53 |  |
| api | android | `notification_policy` | native | pass | 79 |  |
| api | android | `notification_policy` | stock | pass | 437 |  |
| api | android | `notify` | - | pass | 13 |  |
| api | ios | `notify` | - | pass | 8 |  |
| api | android | `observe` | native | pass | 228 |  |
| api | android | `observe` | stock | pass | 2003 |  |
| api | ios | `observe` | native | pass | 616 |  |
| api | ios | `observe` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `observe_stop` | - | pass | 545 |  |
| api | ios | `observe_stop` | - | pass | 719 |  |
| api | android | `open_url` | - | pass | 32 |  |
| api | ios | `open_url` | - | pass | 79 |  |
| api | android | `park` | - | pass | 10342 |  |
| api | ios | `park` | - | pass | 11706 |  |
| api | android | `perf_baseline` | - | skip | 3 | environment: no samples of any metric on `simee_e2e_085016` between 1796978556649 and 1796979156649: nothing to make a baseline of (perf_metrics lists what was recorded) |
| api | ios | `perf_baseline` | - | skip | 0 | environment: no samples of any metric on `D6367F33-E0E8-461F-B6C9-F282B8520FF4` between 1796978658875 and 1796979258875: nothing to make a baseline of (perf_metrics lists what was recorded) |
| api | android | `perf_baselines` | - | pass | 0 |  |
| api | ios | `perf_baselines` | - | pass | 0 |  |
| api | android | `perf_check` | - | pass | 13 |  |
| api | ios | `perf_check` | - | pass | 0 |  |
| api | android | `perf_metrics` | - | pass | 0 |  |
| api | ios | `perf_metrics` | - | pass | 0 |  |
| api | android | `perf_record` | - | pass | 0 |  |
| api | ios | `perf_record` | - | pass | 0 |  |
| api | android | `perf_record_delete` | - | pass | 11 |  |
| api | ios | `perf_record_delete` | - | pass | 18 |  |
| api | android | `perf_record_open` | - | pass | 119 |  |
| api | ios | `perf_record_open` | - | pass | 86 |  |
| api | android | `perf_records` | - | pass | 0 |  |
| api | ios | `perf_records` | - | pass | 0 |  |
| api | android | `perf_retention` | - | pass | 0 |  |
| api | ios | `perf_retention` | - | pass | 0 |  |
| api | android | `perf_series` | - | pass | 6 |  |
| api | ios | `perf_series` | - | pass | 0 |  |
| api | android | `phone_call` | - | pass | 1 |  |
| api | android | `pinch` | - | pass | 322 |  |
| api | ios | `pinch` | - | pass | 322 |  |
| api | ios | `pointer` | - | skip | 0 | the iOS pointer needs an iPad: the harness device is an iPhone |
| api | android | `port_reverse` | - | pass | 18 |  |
| api | android | `port_reverse#add` | - | pass | 72 |  |
| api | android | `prefs_batch` | - | pass | 184 |  |
| api | ios | `prefs_batch` | - | pass | 179 |  |
| api | android | `prefs_delete` | - | pass | 191 |  |
| api | ios | `prefs_delete` | - | pass | 179 |  |
| api | android | `prefs_read` | - | pass | 154 |  |
| api | ios | `prefs_read` | - | pass | 0 |  |
| api | android | `prefs_stores` | - | pass | 79 |  |
| api | ios | `prefs_stores` | - | pass | 4 |  |
| api | android | `prefs_watch` | - | pass | 74 |  |
| api | ios | `prefs_watch` | - | pass | 10 |  |
| api | android | `prefs_write` | - | pass | 175 |  |
| api | ios | `prefs_write` | - | pass | 187 |  |
| api | android | `privacy` | - | pass | 90 |  |
| api | ios | `privacy` | - | pass | 103 |  |
| api | android | `processes` | - | pass | 22 |  |
| api | ios | `processes` | - | pass | 6 |  |
| api | android | `profile` | - | pass | 7758 |  |
| api | ios | `profile` | - | pass | 486 |  |
| api | android | `profile_vm` | - | pass | 2207 |  |
| api | android | `pull_file` | native | pass | 15 |  |
| api | android | `pull_file` | stock | pass | 20 |  |
| api | android | `push` | - | skip | 8 | environment: dev.jasonpearson.automobile.playground has no receiver for com.google.android.c2dm.intent.RECEIVE: it doesn't use Firebase Cloud Messaging (or isn't installed; `apps` lists what is) |
| api | ios | `push` | - | pass | 732 |  |
| api | android | `push_file` | native | pass | 21 |  |
| api | android | `push_file` | stock | pass | 63 |  |
| api | android | `read` | - | pass | 48 |  |
| api | ios | `read` | - | pass | 0 |  |
| api | android | `reclaim` | - | pass | 256 |  |
| api | ios | `reclaim` | - | pass | 2352 |  |
| api | android | `record_mark` | - | pass | 17 |  |
| api | ios | `record_mark` | - | pass | 10 |  |
| api | android | `record_ring` | - | pass | 83 |  |
| api | ios | `record_ring` | - | pass | 58 |  |
| api | android | `record_save` | - | pass | 48 |  |
| api | ios | `record_save` | - | pass | 38 |  |
| api | android | `record_start` | - | pass | 315 |  |
| api | ios | `record_start` | - | pass | 104 |  |
| api | android | `record_status` | - | pass | 8 |  |
| api | ios | `record_status` | - | pass | 0 |  |
| api | android | `record_stop` | - | pass | 173 |  |
| api | ios | `record_stop` | - | pass | 70 |  |
| api | android | `recording` | - | pass | 6 |  |
| api | ios | `recording` | - | pass | 0 |  |
| api | android | `recording_attach` | - | pass | 11 |  |
| api | ios | `recording_attach` | - | pass | 12 |  |
| api | android | `recording_delete` | - | pass | 3 |  |
| api | ios | `recording_delete` | - | pass | 1 |  |
| api | android | `recording_events` | - | pass | 2 |  |
| api | ios | `recording_events` | - | pass | 0 |  |
| api | android | `recording_export` | - | pass | 2030 |  |
| api | ios | `recording_export` | - | pass | 2016 |  |
| api | android | `recording_frame` | - | pass | 82 |  |
| api | ios | `recording_frame` | - | pass | 31 |  |
| api | android | `recordings` | - | pass | 0 |  |
| api | ios | `recordings` | - | pass | 1 |  |
| api | ios | `remote_swipe` | - | skip | 0 | tvOS only |
| api | android | `rename` | - | skip | 0 | renaming an AVD renames its directory and its id, which the rest of the run names: covered by the e2e_android test |
| api | ios | `rename` | - | pass | 15 |  |
| api | ios | `repair_input` | - | pass | 10802 |  |
| api | android | `reset` | - | pass | 57 |  |
| api | ios | `reset` | - | pass | 16 |  |
| api | android | `reset#capture` | - | pass | 26 |  |
| api | ios | `reset#capture` | - | pass | 11 |  |
| api | android | `reset#forget` | - | pass | 1 |  |
| api | ios | `reset#forget` | - | pass | 0 |  |
| api | android | `reset#status` | - | pass | 15 |  |
| api | ios | `reset#status` | - | pass | 12 |  |
| api | ios | `reset_keychain` | - | pass | 10 |  |
| api | android | `rm` | - | pass | 30 |  |
| api | ios | `rm` | - | pass | 0 |  |
| api | android | `rotary` | - | skip | 0 | a watch's Digital Crown (iOS) or a Wear OS rotary input: the harness device is a phone |
| api | ios | `rotary` | - | skip | 0 | a watch's Digital Crown (iOS) or a Wear OS rotary input: the harness device is a phone |
| api | android | `rotate` | - | pass | 78 |  |
| api | ios | `rotate` | - | pass | 3 |  |
| api | android | `runtimes` | - | pass | 2 |  |
| api | ios | `runtimes` | - | pass | 1 |  |
| api | android | `safe_area` | - | pass | 24 |  |
| api | ios | `safe_area` | - | pass | 2 |  |
| api | android | `scene_describe` | - | pass | 10 |  |
| api | ios | `scene_describe` | - | pass | 10 |  |
| api | android | `scene_get` | - | pass | 0 |  |
| api | ios | `scene_get` | - | pass | 0 |  |
| api | android | `scene_locate` | - | pass | 1 |  |
| api | ios | `scene_locate` | - | pass | 24 |  |
| api | android | `scene_play` | - | pass | 0 |  |
| api | ios | `scene_play` | - | pass | 6 |  |
| api | android | `scene_record` | - | pass | 1 |  |
| api | ios | `scene_record` | - | pass | 13 |  |
| api | android | `scene_render` | - | pass | 28 |  |
| api | ios | `scene_render` | - | pass | 36 |  |
| api | android | `scene_set` | - | pass | 0 |  |
| api | ios | `scene_set` | - | pass | 0 |  |
| api | android | `scene_tap` | - | pass | 10 |  |
| api | ios | `scene_tap` | - | pass | 293 |  |
| api | android | `screen` | - | pass | 6 |  |
| api | ios | `screen` | - | pass | 3 |  |
| api | android | `screen_awake` | native | skip | 0 | help: no native path on android yet |
| api | android | `screen_awake` | stock | pass | 18 |  |
| api | ios | `screen_awake` | - | pass | 0 |  |
| api | android | `screen_awake#off` | native | skip | 0 | help: no native path on android yet |
| api | android | `screen_awake#off` | stock | pass | 54 |  |
| api | ios | `screen_awake#off` | - | pass | 0 |  |
| api | android | `screen_awake#on` | native | skip | 0 | help: no native path on android yet |
| api | android | `screen_awake#on` | stock | pass | 1020 |  |
| api | ios | `screen_awake#on` | - | pass | 0 |  |
| api | android | `screen_compare` | - | pass | 302 |  |
| api | ios | `screen_compare` | - | pass | 766 |  |
| api | android | `screen_lock` | native | skip | 0 | help: no native path on android yet |
| api | android | `screen_lock` | stock | pass | 78 |  |
| api | android | `screenshot` | native | pass | 17 |  |
| api | android | `screenshot` | stock | pass | 211 |  |
| api | ios | `screenshot` | native | pass | 11 |  |
| api | ios | `screenshot` | stock | pass | 486 |  |
| api | android | `screenshot#jpeg` | native | pass | 8 |  |
| api | android | `screenshot#jpeg` | stock | pass | 158 |  |
| api | ios | `screenshot#jpeg` | native | pass | 4 |  |
| api | ios | `screenshot#jpeg` | stock | pass | 419 |  |
| api | android | `screenshot_compare` | - | pass | 12 |  |
| api | ios | `screenshot_compare` | - | pass | 17 |  |
| api | android | `scroll` | - | pass | 456 |  |
| api | ios | `scroll` | - | pass | 460 |  |
| api | android | `select` | - | pass | 346 |  |
| api | ios | `select` | native | pass | 14 |  |
| api | ios | `select` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `sensor` | - | pass | 1 |  |
| api | android | `settings` | native | pass | 22 |  |
| api | android | `settings` | stock | pass | 24 |  |
| api | android | `settings#put` | native | pass | 3 |  |
| api | android | `settings#put` | stock | pass | 19 |  |
| api | android | `settle` | - | pass | 10299 |  |
| api | ios | `settle` | native | pass | 13768 |  |
| api | ios | `settle` | stock | pass | 10728 |  |
| api | android | `shake` | - | pass | 341 |  |
| api | ios | `shake` | native | pass | 1 |  |
| api | ios | `shake` | stock | pass | 262 |  |
| api | android | `shutdown` | - | pass | 135 |  |
| api | ios | `shutdown` | - | pass | 3301 |  |
| api | android | `sms` | - | pass | 1 |  |
| api | android | `startup_time` | - | pass | 973 |  |
| api | ios | `startup_time` | - | pass | 10585 |  |
| api | android | `status_bar` | - | pass | 29 |  |
| api | ios | `status_bar` | - | pass | 4 |  |
| api | android | `storage` | - | pass | 331 |  |
| api | ios | `storage` | - | pass | 8158 |  |
| api | android | `storage_mark` | - | pass | 150 |  |
| api | ios | `storage_mark` | - | pass | 2389 |  |
| api | android | `stream_start` | - | pass | 143 | expected error: WHIP http://127.0.0.1:9/whip: Connection refused (os error 61) |
| api | ios | `stream_start` | - | pass | 143 | expected error: WHIP http://127.0.0.1:9/whip: Connection refused (os error 61) |
| api | android | `stream_status` | - | pass | 5 | expected error: no stream `e2e-none` (it was stopped, or its lease lapsed); `streams` lists the running ones |
| api | ios | `stream_status` | - | pass | 0 | expected error: no stream `e2e-none` (it was stopped, or its lease lapsed); `streams` lists the running ones |
| api | android | `stream_stop` | - | pass | 22 | expected error: no stream `e2e-none` (it was stopped, or its lease lapsed); `streams` lists the running ones |
| api | ios | `stream_stop` | - | pass | 0 | expected error: no stream `e2e-none` (it was stopped, or its lease lapsed); `streams` lists the running ones |
| api | android | `streams` | - | pass | 5 |  |
| api | ios | `streams` | - | pass | 3 |  |
| api | android | `stylus` | - | pass | 1 |  |
| api | ios | `stylus` | - | skip | 0 | Apple Pencil needs an iPad: the harness device is an iPhone |
| api | android | `swipe` | native | pass | 323 |  |
| api | android | `swipe` | stock | pass | 332 |  |
| api | ios | `swipe` | - | pass | 325 |  |
| api | android | `system` | native | pass | 28 |  |
| api | android | `system` | stock | pass | 81 |  |
| api | android | `system#set` | native | pass | 16 |  |
| api | android | `system#set` | stock | pass | 137 |  |
| api | android | `tap` | native | pass | 12 |  |
| api | android | `tap` | stock | pass | 12 |  |
| api | ios | `tap` | - | pass | 24 |  |
| api | android | `tasks` | native | skip | 0 | help: no native path on android yet |
| api | android | `tasks` | stock | pass | 79 |  |
| api | android | `terminate` | - | pass | 42 |  |
| api | ios | `terminate` | - | pass | 14 |  |
| api | android | `thumbnail` | - | pass | 4 |  |
| api | ios | `thumbnail` | - | pass | 4 |  |
| api | android | `thumbnail#off` | - | pass | 0 |  |
| api | ios | `thumbnail#off` | - | pass | 0 |  |
| api | android | `tooling_apply` | - | skip | 0 | switches the host's tooling: host-wide |
| api | ios | `tooling_apply` | - | skip | 0 | switches the host's tooling: host-wide |
| api | android | `tooling_check` | - | pass | 249 |  |
| api | ios | `tooling_check` | - | pass | 644 |  |
| api | android | `tooling_cleanup` | - | pass | 1538 |  |
| api | ios | `tooling_cleanup` | - | pass | 7365 |  |
| api | android | `tooling_install` | - | skip | 0 | downloads into the host's Android SDK: host-wide, not a throwaway device's |
| api | android | `tooling_inventory` | - | pass | 2226 |  |
| api | ios | `tooling_inventory` | - | pass | 1723 |  |
| api | android | `tooling_pin` | - | pass | 161 |  |
| api | ios | `tooling_pin` | - | pass | 548 |  |
| api | android | `tooling_policy` | - | pass | 257 |  |
| api | android | `tooling_rollback` | - | skip | 0 | restores the host's tooling: host-wide |
| api | ios | `tooling_setup` | - | skip | 0 | installs Xcode runtimes on the host: host-wide |
| api | ios | `tooling_setup_plan` | - | pass | 4575 |  |
| api | android | `tooling_stage` | - | skip | 0 | downloads a tooling update for the host: host-wide |
| api | ios | `tooling_stage` | - | skip | 0 | downloads a tooling update for the host: host-wide |
| api | ios | `tooling_xcode` | - | pass | 9 |  |
| api | android | `touch` | - | pass | 1 |  |
| api | ios | `touch` | - | pass | 3 |  |
| api | android | `touch_latency` | - | pass | 2734 |  |
| api | android | `touch_latency#swipe` | - | pass | 2846 |  |
| api | android | `touchpad` | - | skip | 0 | a ChromeOS or Android desktop touchpad: phone images have none |
| api | android | `traffic` | - | pass | 47 |  |
| api | ios | `traffic` | - | pass | 1249 |  |
| api | android | `type` | - | pass | 33 |  |
| api | ios | `type` | native | pass | 31 |  |
| api | ios | `type` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `ui_updates` | - | pass | 2303 |  |
| api | ios | `ui_updates` | - | pass | 5300 |  |
| api | android | `uninstall` | - | pass | 43 |  |
| api | ios | `uninstall` | - | pass | 66 |  |
| api | android | `unlink` | - | pass | 22 |  |
| api | ios | `unlink` | - | pass | 14 |  |
| api | android | `unpark` | - | pass | 5 |  |
| api | ios | `unpark` | - | pass | 2076 |  |
| api | android | `users` | native | pass | 54 |  |
| api | android | `users` | stock | pass | 157 |  |
| api | android | `vehicle` | - | skip | 0 | Android Automotive only: an API 36 phone has no vehicle HAL |
| api | ios | `vision` | - | skip | 0 | visionOS only |
| api | android | `wait_for_app_state` | native | pass | 22 |  |
| api | android | `wait_for_app_state` | stock | pass | 36 |  |
| api | ios | `wait_for_app_state` | native | pass | 8588 |  |
| api | ios | `wait_for_app_state` | stock | pass | 1480 |  |
| api | android | `wait_idle` | native | pass | 556 |  |
| api | android | `wait_idle` | stock | pass | 355 |  |
| api | ios | `wait_idle` | - | pass | 314 |  |
| api | android | `wake_and_unlock` | native | pass | 53 |  |
| api | android | `wake_and_unlock` | stock | pass | 54 |  |
| api | ios | `wake_and_unlock` | native | pass | 8 |  |
| api | ios | `wake_and_unlock` | stock | skip | 0 | help: no stock path on ios yet |
| api | android | `watch` | - | pass | 110 |  |
| api | ios | `watch` | - | pass | 86 |  |
| api | ios | `watch_gesture` | - | skip | 0 | watchOS only |
| api | android | `widgets` | native | pass | 22 |  |
| api | android | `widgets` | stock | pass | 58 |  |
| api | android | `window_mode` | native | skip | 0 | help: no native path on android yet |
| api | android | `window_mode` | stock | pass | 34 |  |
| api | android | `write` | - | pass | 89 |  |
| api | ios | `write` | - | pass | 0 |  |
| api | android | `xr` | - | skip | 0 | Android XR images only |
| cli | host | `--version` | - | pass | 27 |  |
| cli | android | `apps` | - | pass | 30 |  |
| cli | ios | `apps` | - | pass | 102 |  |
| cli | android | `call a11y_tree` | - | pass | 1988 |  |
| cli | ios | `call a11y_tree (native)` | - | pass | 259 |  |
| cli | ios | `call a11y_tree (stock)` | - | pass | 2041 |  |
| cli | android | `call app_info (native)` | - | pass | 250 |  |
| cli | ios | `call app_info (native)` | - | fail | 40 | Error: `com.apple.Preferences` has no bundle container on this device (not installed, or a system app) |
| cli | android | `call app_info (stock)` | - | pass | 347 |  |
| cli | ios | `call app_info (stock)` | - | pass | 982 |  |
| cli | android | `call app_state (native)` | - | pass | 36 |  |
| cli | ios | `call app_state (native)` | - | pass | 46 |  |
| cli | android | `call app_state (stock)` | - | pass | 61 |  |
| cli | ios | `call app_state (stock)` | - | pass | 1140 |  |
| cli | android | `call apps` | - | pass | 31 |  |
| cli | ios | `call apps` | - | pass | 36 |  |
| cli | ios | `call button` | - | pass | 67 |  |
| cli | android | `call button (native)` | - | pass | 25 |  |
| cli | android | `call button (stock)` | - | pass | 27 |  |
| cli | android | `call clipboard_get` | - | pass | 11 |  |
| cli | ios | `call clipboard_get` | - | pass | 1160 |  |
| cli | android | `call clipboard_set` | - | pass | 10 |  |
| cli | ios | `call clipboard_set` | - | pass | 1166 |  |
| cli | android | `call devices` | - | pass | 37 |  |
| cli | ios | `call devices` | - | pass | 2618 |  |
| cli | android | `call doctor` | - | pass | 491 |  |
| cli | ios | `call doctor` | - | pass | 983 |  |
| cli | android | `call exec` | - | pass | 26 |  |
| cli | ios | `call exec` | - | pass | 79 |  |
| cli | android | `call foreground (native)` | - | pass | 73 |  |
| cli | ios | `call foreground (native)` | - | pass | 4472 |  |
| cli | android | `call foreground (stock)` | - | pass | 112 |  |
| cli | ios | `call foreground (stock)` | - | pass | 1893 |  |
| cli | android | `call getprop (native)` | - | pass | 22 |  |
| cli | android | `call getprop (stock)` | - | pass | 47 |  |
| cli | android | `call help` | - | pass | 13 |  |
| cli | ios | `call help` | - | pass | 124 |  |
| cli | android | `call host` | - | pass | 14 |  |
| cli | ios | `call host` | - | pass | 98 |  |
| cli | android | `call identity` | - | pass | 11 |  |
| cli | ios | `call identity` | - | pass | 34 |  |
| cli | android | `call info` | - | pass | 17 |  |
| cli | ios | `call info` | - | pass | 47 |  |
| cli | ios | `call key` | - | pass | 36 |  |
| cli | android | `call key (native)` | - | pass | 42 |  |
| cli | android | `call key (stock)` | - | pass | 27 |  |
| cli | android | `call logs (native)` | - | pass | 41 |  |
| cli | ios | `call logs (native)` | - | pass | 1057 |  |
| cli | android | `call logs (stock)` | - | pass | 48 |  |
| cli | ios | `call logs (stock)` | - | pass | 1750 |  |
| cli | android | `call observe (native)` | - | pass | 203 |  |
| cli | ios | `call observe (native)` | - | pass | 946 |  |
| cli | android | `call observe (stock)` | - | pass | 1959 |  |
| cli | android | `call open_url` | - | pass | 69 |  |
| cli | ios | `call open_url` | - | pass | 131 |  |
| cli | android | `call screen` | - | pass | 21 |  |
| cli | ios | `call screen` | - | pass | 87 |  |
| cli | android | `call screenshot (native)` | - | pass | 31 |  |
| cli | ios | `call screenshot (native)` | - | pass | 118 |  |
| cli | android | `call screenshot (stock)` | - | pass | 517 |  |
| cli | ios | `call screenshot (stock)` | - | pass | 2495 |  |
| cli | android | `call settings (native)` | - | pass | 18 |  |
| cli | android | `call settings (stock)` | - | pass | 28 |  |
| cli | ios | `call swipe` | - | pass | 360 |  |
| cli | android | `call swipe (native)` | - | pass | 330 |  |
| cli | android | `call swipe (stock)` | - | pass | 346 |  |
| cli | ios | `call tap` | - | pass | 103 |  |
| cli | android | `call tap (native)` | - | pass | 26 |  |
| cli | android | `call tap (stock)` | - | pass | 27 |  |
| cli | android | `call type` | - | pass | 47 |  |
| cli | ios | `call type (native)` | - | pass | 51 |  |
| cli | android | `call wait_for_app_state (native)` | - | pass | 15027 |  |
| cli | ios | `call wait_for_app_state (native)` | - | pass | 15045 |  |
| cli | android | `call wait_for_app_state (stock)` | - | pass | 15053 |  |
| cli | ios | `call wait_for_app_state (stock)` | - | pass | 15776 |  |
| cli | ios | `call wait_idle` | - | pass | 826 |  |
| cli | android | `call wait_idle (native)` | - | pass | 344 |  |
| cli | android | `call wait_idle (stock)` | - | pass | 463 |  |
| cli | host | `doctor` | - | pass | 1575 |  |
| cli | android | `getprop` | - | pass | 19 |  |
| cli | host | `help` | - | pass | 110 |  |
| cli | host | `list` | - | pass | 1483 |  |
| cli | android | `safe-area` | - | pass | 41 |  |
| cli | ios | `safe-area` | - | pass | 61 |  |
| cli | android | `screenshot` | - | pass | 39 |  |
| cli | ios | `screenshot` | - | pass | 257 |  |
| cli | android | `settle` | - | pass | 10249 |  |
| cli | ios | `settle` | - | pass | 10255 |  |
| cli | android | `thumbnail` | - | pass | 32 |  |
| cli | ios | `thumbnail` | - | pass | 40 |  |
| cli | android | `users` | - | pass | 224 |  |
| desk | host | `--list-environments` | - | pass | 31 |  |
| desk | host | `--snap` | - | skip | 24 | this desktop build has no headless tooling (a release build; pass a debug build with --desktop) |
| mcp | android | `a11y_tree` | - | pass | 1972 |  |
| mcp | ios | `a11y_tree` | native | pass | 107 |  |
| mcp | ios | `a11y_tree` | stock | pass | 1786 |  |
| mcp | android | `app_info` | native | pass | 240 |  |
| mcp | android | `app_info` | stock | pass | 431 |  |
| mcp | ios | `app_info` | native | fail | 2 | `com.apple.Preferences` has no bundle container on this device (not installed, or a system app) |
| mcp | ios | `app_info` | stock | pass | 434 |  |
| mcp | android | `app_state` | native | pass | 24 |  |
| mcp | android | `app_state` | stock | pass | 77 |  |
| mcp | ios | `app_state` | native | pass | 44 |  |
| mcp | ios | `app_state` | stock | pass | 699 |  |
| mcp | android | `apps` | - | pass | 13 |  |
| mcp | ios | `apps` | - | pass | 16 |  |
| mcp | android | `button` | native | pass | 12 |  |
| mcp | android | `button` | stock | pass | 12 |  |
| mcp | ios | `button` | - | pass | 11 |  |
| mcp | android | `clipboard_get` | - | pass | 3 |  |
| mcp | ios | `clipboard_get` | - | pass | 278 |  |
| mcp | android | `clipboard_set` | - | pass | 5 |  |
| mcp | ios | `clipboard_set` | - | pass | 657 |  |
| mcp | android | `devices` | - | pass | 6 |  |
| mcp | ios | `devices` | - | pass | 160 |  |
| mcp | android | `doctor` | - | pass | 356 |  |
| mcp | ios | `doctor` | - | pass | 421 |  |
| mcp | android | `exec` | - | pass | 21 |  |
| mcp | ios | `exec` | - | pass | 55 |  |
| mcp | android | `foreground` | native | pass | 41 |  |
| mcp | android | `foreground` | stock | pass | 83 |  |
| mcp | ios | `foreground` | native | pass | 679 |  |
| mcp | ios | `foreground` | stock | pass | 1440 |  |
| mcp | android | `getprop` | native | pass | 9 |  |
| mcp | android | `getprop` | stock | pass | 22 |  |
| mcp | android | `help` | - | pass | 4 |  |
| mcp | ios | `help` | - | pass | 7 |  |
| mcp | android | `host` | - | pass | 0 |  |
| mcp | ios | `host` | - | pass | 17 |  |
| mcp | android | `identity` | - | pass | 1 |  |
| mcp | ios | `identity` | - | pass | 2 |  |
| mcp | android | `info` | - | pass | 5 |  |
| mcp | ios | `info` | - | pass | 6 |  |
| mcp | host | `initialize` | - | pass | 6 |  |
| mcp | android | `key` | native | pass | 29 |  |
| mcp | android | `key` | stock | pass | 13 |  |
| mcp | ios | `key` | - | pass | 27 |  |
| mcp | android | `logs` | native | pass | 24 |  |
| mcp | android | `logs` | stock | pass | 43 |  |
| mcp | ios | `logs` | native | pass | 862 |  |
| mcp | ios | `logs` | stock | pass | 1365 |  |
| mcp | android | `observe` | native | pass | 197 |  |
| mcp | android | `observe` | stock | pass | 1961 |  |
| mcp | ios | `observe` | native | pass | 134 |  |
| mcp | android | `open_url` | - | pass | 45 |  |
| mcp | ios | `open_url` | - | pass | 25 |  |
| mcp | host | `prompts/list` | - | pass | 1 | 6 prompts |
| mcp | host | `resources/list` | - | pass | 390 | 73 resources |
| mcp | android | `screen` | - | pass | 2 |  |
| mcp | ios | `screen` | - | pass | 27 |  |
| mcp | android | `screenshot` | native | pass | 39 |  |
| mcp | android | `screenshot` | stock | pass | 210 |  |
| mcp | ios | `screenshot` | native | pass | 46 |  |
| mcp | ios | `screenshot` | stock | pass | 1524 |  |
| mcp | android | `settings` | native | pass | 3 |  |
| mcp | android | `settings` | stock | pass | 10 |  |
| mcp | android | `swipe` | native | pass | 322 |  |
| mcp | android | `swipe` | stock | pass | 315 |  |
| mcp | ios | `swipe` | - | pass | 320 |  |
| mcp | android | `tap` | native | pass | 11 |  |
| mcp | android | `tap` | stock | pass | 11 |  |
| mcp | ios | `tap` | - | pass | 17 |  |
| mcp | host | `tools/list` | - | pass | 34 | 288 tools |
| mcp | android | `type` | - | pass | 33 |  |
| mcp | ios | `type` | native | pass | 32 |  |
| mcp | android | `wait_for_app_state` | native | pass | 15027 |  |
| mcp | android | `wait_for_app_state` | stock | pass | 15114 |  |
| mcp | ios | `wait_for_app_state` | native | pass | 15071 |  |
| mcp | ios | `wait_for_app_state` | stock | pass | 15052 |  |
| mcp | android | `wait_idle` | native | pass | 318 |  |
| mcp | android | `wait_idle` | stock | pass | 370 |  |
| mcp | ios | `wait_idle` | - | pass | 501 |  |
