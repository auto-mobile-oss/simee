---
kind: fixed
---
An SDK download names, and records your acceptance of, the license of the version it fetches (#4245). When Google
listed a dev version of the same package under the preview license, `emu -provision` and `simee`'s installs asked for
that license for the stable version, which is under the Android SDK License.
