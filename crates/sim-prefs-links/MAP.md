# crates/sim-prefs-links: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `lib.rs` (the crate's seam, #3424: `prefs` and `links`, which `simee-api` re-exports; `simee-api` fills in the iOS and Android hosts through `links::PairHost`, `links::records::RecordHost` and `prefs::Session::backend_in_set`)
- `links.rs` (`link`, `unlink`, `links` and `link_status`: CoreSimulator's watch pairs through `PairHost`, simee's records through `RecordHost`, `companions` and `delete_unlinking`; the hosts built on `simee-api`'s `Session` are its `links.rs`)
- `links/records.rs` (simee's link records in each member's `links.json`, #535: headset-phone and network links, forwards, the `RecordHost` seam and its fake)
- `links/wear.rs` (Wear OS `watch-phone` links between Android devices, #445: the bridge, the handshake, Play-less pairs and their reconcile; tests in `links/wear/tests.rs`)
- `per_set.rs` (what a session keeps per iOS device set, #409: `PerSet`, `MAX_SETS` and macOS's `Opener`)
- `prefs.rs` (`prefs_*`: the typed API over a `Backend`, batches, the change feed, `Session`; the backends are `prefs/android.rs` and `prefs/ios.rs`)
- `prefs/android.rs` (SharedPreferences and DataStore over adb; XML in `prefs/android/xml.rs`, DataStore's protobuf in `prefs/android/datastore.rs`, tests in `prefs/android/tests.rs`)
- `prefs/fake.rs` (a fake backend for tests, behind the `testing` feature for `simee-api`'s)
- `prefs/ios.rs` (iOS user defaults from the simulator's files and cfprefsd; the in-device observer is `prefs/ios/prefswatch.m`, tests in `prefs/ios/tests.rs`, macOS only)
- `prefs/plist.rs` (the binary and XML property list decoder and encoder iOS defaults use)
- `prefs/value.rs` (`PrefValue`, `Type` and `Date`: the typed values and their JSON forms)
