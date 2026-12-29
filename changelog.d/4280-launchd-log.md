---
kind: fixed
---
macOS: `simee service install --launchd` starts for an account other than root (#4280). The daemon's log in `/var/log` couldn't be
created by that account, so launchd never started simee, while `install` said it had. Install again to fix a service that is there.
