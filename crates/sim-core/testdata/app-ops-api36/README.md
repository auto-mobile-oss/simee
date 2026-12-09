Fixtures for #2778 (app ops). Captured 2026-12-08 from AVD lane1542b-api36: Android 16 (API 36),
system image system-images/android-36/google_apis/arm64-v8a, run by simee emu (stock backend over adb).
Package: com.android.chrome (uid 10153, targetSdk 34, declares POST_NOTIFICATIONS; it started with the permission
not granted, so the "initial" state is already ungranted).

Files (all `adb -s emulator-5554 shell ...`):
- appops-get-<n>.txt                       `appops get com.android.chrome`
- appops-get-POST_NOTIFICATION-<n>.txt     `appops get com.android.chrome POST_NOTIFICATION`
- dumpsys-notification-<n>.txt             `dumpsys notification --noredact`, trimmed to the header and the
                                           package's AppSettings line (system notification records omitted)
States: 1-initial; 2-after-revoke (`pm revoke ... android.permission.POST_NOTIFICATIONS`);
3-after-deny (`cmd appops set com.android.chrome POST_NOTIFICATION deny`);
4-after-grant-default (`cmd appops set ... default`, then `pm grant ...`; extra, for the granted shape).

Observations: `appops get <pkg> POST_NOTIFICATION` prints `Uid mode: POST_NOTIFICATION: ignore` (the uid-level mode,
which is what governs the app here) in every state; states 3 and 4 also print a second, package-level line
`POST_NOTIFICATION: allow`. `cmd appops set ... deny` returned rc 0 but the package line read `allow`, not `deny`
(the capture is in file 3): a parser must not take the package line as the effective mode, and must treat the uid-mode
line as the one that counts. The full `appops get <pkg>` output starts with `Uid mode:` for the first op and then one `OP: mode` line per op.
Restored afterward: permission revoked, `appops reset` run. Residual: the package line `POST_NOTIFICATION: allow` still prints
where the initial capture had only the uid-mode line.
