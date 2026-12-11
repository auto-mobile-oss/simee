---
kind: added
---
iOS goldens (#1100): `golden_ensure`, `golden_list` and `boot_many {clone_from}`; each boot slot clones its own device just before booting it, and a golden can take a launchd profile for its one boot so its clones inherit a cheaper device.
