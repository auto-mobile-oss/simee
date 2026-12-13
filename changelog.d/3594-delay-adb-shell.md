---
kind: added
---
emu's `-delay-adb` (adb clients wait, the device `offline`, until the guest reports boot
completed), `-shell` and `-shell-serial stdio` (the guest console on the terminal: stdin goes to
it, its output to stdout, and `androidboot.console` names it, as stock sets it) are acted on
(#3594); they were ignored with a warning. Other `-shell-serial` devices are refused.
