---
kind: changed
---
x86_64 images of API 31 and later boot about 2 s faster (#4826): the first stage of their `/init` waits twice for a link that these
images never make. emu changes two bytes of `/init` in the guest's memory so it doesn't wait. The image files stay as they are, and
what Android verifies and mounts is the same. `EMU_INIT_WAIT=stock`, or `simee.init.wait=stock` in the AVD's `config.ini`, boots
`/init` as shipped, and so does an `/init` emu doesn't recognise; the log says which happened
([docs/android.md](docs/android.md#what-emu-changes-in-the-android-image)).
