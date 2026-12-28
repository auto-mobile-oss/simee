---
kind: added
---
`host_app` (`simee host-app`, experimental): starts an APK's activity on host ART with no emulator, does a list of steps (`tap`, `hold`, `swipe`, `text`, `back`, `observe`, `screenshot`) and answers what each showed. It lists every system call and native function that only got a default answer, and `strict` ends the run at the first one that isn't reviewed as harmless; a simple app starts with none (#4487). The app's code is confined to its run's folder with no network, and isn't run where that can't be set up; `--no-sandbox` turns it off, and is needed on Linux for now (#5573). Native libraries of the app aren't loaded yet.
