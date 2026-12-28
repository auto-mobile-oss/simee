---
kind: fixed
---
`simee tooling setup --platform android` works with `--accept-android-sdk-license` and with
`SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1`: it had stopped before the plan, saying that `tooling_setup_plan`
has no such parameter (#4826).
