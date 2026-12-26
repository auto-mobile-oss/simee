---
kind: added
---
`slim-wallpaper`, an iOS launchd profile: `slim` with the home and lock screen wallpaper left on (#2736). `boot`, `boot_many`, `create`, `golden_ensure` and `profile` take it. Once the device settles, simee stops the wallpaper gallery's idle extensions, which hold most of the wallpaper's memory; `profile.posters_stopped` says how many.
