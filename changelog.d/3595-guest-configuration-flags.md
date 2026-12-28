---
kind: added
---
`emu` acts on the SDK emulator's guest configuration flags instead of ignoring them: `-timezone`, `-change-locale`, `-change-language`, `-change-country`, `-selinux`, `-lowram`, `-append-userspace-opt`, `-bootchart`, `-dalvik-vm-checkjni`, `-phone-number` and `-no-sim`, with the properties stock gives API 30 and API 36 guests. `-feature` (and `ANDROID_EMULATOR_FEATURES`) turns nine image features on or off and still names the ones it ignores (docs/android.md, "Guest configuration flags").
