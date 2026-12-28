---
kind: fixed
---
Images of Android's minor releases (`36.1`, `37.0`, `37.2`) count as API 36 and 37 instead of an unknown level (#5199). In `emu`, watches on them get the heart rate and wrist tilt sensors, arm64 guests see the CPU's branch target identification, and netsim gets their SDK version, as it does from the stock emulator. `increase_contrast` sets the system contrast level on them too, and a refusal to create or boot an image for another architecture names the `emu -provision` command for that minor release.
