---
kind: added
---
Android `install` options (#4780): bundletool `.apks` sets and directories of splits; `bundle` signs an `.aab` with your keystore
and picks its feature modules; `allow_destructive_recovery` uninstalls the app that is there, with its data, when it is newer or
signed with another key, and installs again; `signing_sha256` names the certificates an installed app must have before `install` or
`uninstall` touches it. `uninstall {keep_data: true}` keeps the app's data for its next install.
