---
kind: fixed
---
Android `app_import` (#4963): the app's data is cleared only once the whole archive is on the device, so a failed upload (a full disk, a lost adb connection) leaves the app as it was. The device needs room for both until then.
