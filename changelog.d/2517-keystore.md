---
kind: added
---
`keystore` (`simee keystore`) on Android (#2517) lists an app's KeyStore aliases, deletes one key or all of them, and exports a
key attestation chain from the CtrlProxy app. Listing and deleting need no code in the app: a debuggable app, or an image with root.
