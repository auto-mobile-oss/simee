---
kind: fixed
---
`host_app` (experimental): Back in an app built for Android 16 (on Android 16), or one whose manifest turns `enableOnBackInvokedCallback` on, goes to its
`OnBackInvokedCallback`s and not to `onBackPressed`, as on a phone (#4487).
