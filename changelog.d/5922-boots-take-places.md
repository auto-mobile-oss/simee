---
kind: fixed
---
A `boot`, `boot_many` or pool pass and a `session_open` started at the same moment no longer both take the farm's last place. While a ceiling or a cap is set, a boot counts the devices other callers are making or booting before they run, and they count its own. Two boots at the same moment don't pass the limit together either. `admission: ignore` still boots past a limit. A session under a cap on boots at once (`android_boots`, `ios_boots`) no longer counts a device that is booting twice (#5922).
