---
kind: added
---
`host_app` on a Mac: `PendingIntent`s work, an app gets the behavior of the Android version it is built for, and the package `android`, the device's `ANDROID_ID`, its storage volume and its name for the system (`Linux`, not `Darwin`) and the hardware it has are there for apps and libraries that ask. Native libraries can name classes that Android lacks, have native methods that start with an underscore, and bring a `DT_INIT` function (#4487).
