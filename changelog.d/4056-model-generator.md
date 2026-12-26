---
kind: added
---
`cargo xtask prototype-models` writes the Kotlin and Swift prototype models under `ondevice/` from simee's own copy of the prototype contract (#4056), which took AutoMobile's TypeScript generator before. With `--check` it writes nothing and names the stale file, and a test fails when either file is stale.
