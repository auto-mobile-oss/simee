---
kind: fixed
---
A host ART built by `scripts/host-art/build` has its security providers, conscrypt and Bouncy Castle (#5088): `MessageDigest`, `SecureRandom`, `UUID.randomUUID()` and `Files.createTempDirectory()` failed.
