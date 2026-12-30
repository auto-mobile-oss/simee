---
kind: fixed
---
A session's clone of an iOS golden boots with the launchd profile the golden was built with, each time a session has to boot it; it was a stock boot, minutes of host load for a `slim` golden. `session_open {profile}` (`simee session-open --profile`) names another, or `none` for a plain boot, and the receipt's `acquisition.profile` says which the boot used. A session no longer boots a clone with the jobs an earlier session's profile left off, and `acquisition.earlier_profiles` names the profiles that were on the simulator before the open and still are; `profile` without a `name` lists them. `profile {undo}` on a shut-down iOS 18.0 simulator now holds at its next boot with a profile too.
