---
kind: added
---
`simee tooling xcode prepare --print` (`tooling_xcode {prepare: "plan"}`) prints what of an Xcode's setup needs root as a script an administrator runs once; it accepts the license it names only with `--accept-license`, and runs only an Xcode in `/Applications` that nobody but root and that administrator can change. `tooling_setup` for a user who can't use sudo ends in `needs_admin` with that script instead of trying `sudo` (`--try-sudo` tries it), and `doctor` and `tooling_check` say per Xcode `license_accepted`, `first_launch_done` and `needs_root` (#6016).
