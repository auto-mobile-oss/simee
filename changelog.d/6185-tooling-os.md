---
kind: added
---
`tooling_stage`, `tooling_inventory`, `tooling_check` and `tooling_setup_plan` can be limited to the simulator OSes a host serves: `os: ["ios"]`, `--os ios`, or `SIMEE_APPLE_OSES=ios` for the whole host. A Mac with several Xcodes that serves only iPhones no longer has to list builds by hand to keep a stage from downloading every tvOS, watchOS and visionOS runtime. The answer says what it was limited to, and without the setting nothing changes. (#6185)
