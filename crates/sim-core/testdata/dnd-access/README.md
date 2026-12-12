Fixtures for #2932 (do-not-disturb access read back). Captured 2026-12-09 with simee emu from throwaway AVDs
(stock backend over adb):

- api36-*: system-images/android-36/google_apis/arm64-v8a (Android 16, API 36)
- api30-*: system-images/android-30/google_apis/arm64-v8a (Android 11, API 30)

Each file is `adb shell dumpsys notification --noredact`, trimmed to its first line and the approval lists of the
`Notification listeners:`, `Notification assistant services:` and `Condition providers:` sections (each section's
`Live` and `Snoozed` lists and everything between the sections omitted), after:

- *-chrome-allowed.txt     `cmd notification allow_dnd com.android.chrome`
- *-chrome-disallowed.txt  `cmd notification disallow_dnd com.android.chrome`

Observations: on API 36, `settings get secure enabled_notification_policy_access_packages` printed `null` in both
states while `Allowed condition providers:` gained and lost com.android.chrome on its `(user: 0 isPrimary: true)`
line. On API 30 the setting and that line listed the same packages in both states. The `isPrimary: false` line holds
the packages of the enabled listeners and assistant, which the setting never listed. The API 36 image grants
com.google.android.dialer access from the start.
