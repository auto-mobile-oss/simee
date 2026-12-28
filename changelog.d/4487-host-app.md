---
kind: added
---
`host_app` (`simee host-app`, experimental): starts an APK's activity on host ART with no emulator, does a list of steps (`tap`, `hold`, `swipe`, `text`, `back`, `observe`, `screenshot`) and answers what each showed. It lists every system call and native function that only got a default answer, and `strict` ends the run at the first one that isn't reviewed as harmless; a simple app starts with none (#4487). Native libraries of the app aren't loaded yet.
