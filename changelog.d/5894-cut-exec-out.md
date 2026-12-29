---
kind: fixed
---
Android: when adb loses the device while simee reads a Compose trace, a method trace or an APK's signing block, the answer is now an error that says so (#5894). Before, a Compose trace could be measured from half its data, and an app's signature could be reported as missing.
