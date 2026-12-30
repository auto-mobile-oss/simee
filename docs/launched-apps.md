# Android apps checked to launch

Apps from [F-Droid](https://f-droid.org) that were installed and launched on simee's Android emulator. The list
isn't complete, and it only holds apps that launched: an app that isn't here may work, may not, or may never have
been tried.

"Launched" means that 15 seconds after `simee launch` the app's process was the one `launch` had started, its
screen was in front, and a screenshot showed that screen. Nothing past the first screen was checked.

| App | Version (code) | First screen | Android image | Date | simee | Command |
| --- | --- | --- | --- | --- | --- | --- |
| Aegis Authenticator | 3.4.3 (82) | its welcome screen | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone com.beemdevelopment.aegis` |
| AntennaPod | 3.13.0 (3130095) | its home screen | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone de.danoeh.antennapod` |
| Breezy Weather | 6.2.3_freenet (60203) | its list of locations | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone org.breezyweather` |
| Feeder | 2.26.0 (4243) | its feed, with articles | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone com.nononsenseapps.feeder` |
| Fossify Notes | 1.7.0 (13) | an empty note, with the keyboard | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone org.fossify.notes` |
| K-9 Mail | 26.1 (39049) | its welcome screen | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone com.fsck.k9` |
| Material Files | 1.7.5 (40) | its request for access to files, over the file list | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone me.zhanghai.android.files` |
| Tasks.org | 15.15 (151504) | its sign-in choices | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone org.tasks` |
| Wikipedia | r/50625-r-2026-12-14 (50625) | its introduction | API 36 | 2026-12-27 | 0.5.1 | `simee launch my-phone org.wikipedia` |

"API 36" is `system-images;android-36;google_apis;arm64-v8a`, revision 7 (build `BE2A.250530.026.F3`), on an
Apple silicon Mac, in a phone of 1080x2400 pixels at 420 dpi.

## Check one yourself

simee doesn't ship these apps. F-Droid serves each at `https://f-droid.org/repo/<package>_<code>.apk`, and its
index has the file's SHA-256. The package is the last word of the row's command.
`simee create` makes a phone of 720x1280 pixels at 320 dpi; these commands were run on one, with Fossify Notes.

```bash
simee create my-phone --system-image 'system-images;android-36;google_apis;arm64-v8a'
simee boot my-phone
curl -fLO https://f-droid.org/repo/org.fossify.notes_13.apk
simee install my-phone org.fossify.notes_13.apk
simee launch my-phone org.fossify.notes
simee screenshot my-phone notes.png
```
