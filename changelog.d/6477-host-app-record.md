---
kind: added
---
`host_app` records its run with `record: true` and shows it to `record_start` and `stream_start` as a device with `show_as`, for Android and iOS apps, through memory shared with the app: an iOS app's frames reach the encoder with no CPU copy, an Android app's with one (#6477).
