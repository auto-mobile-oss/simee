---
kind: added
---
`simee shutdown --all` (API: `shutdown_all`) shuts every running device down at once within a time limit, 90 s by default, and says what became of each. Devices in a session or with a lease, and those the stock emulator runs, are left running and named unless `--force`. `packaging/systemd` has units that run it when the machine stops or an EC2 spot instance gets its notice, and [docs/farm.md](docs/farm.md) says what a host that dies without one loses. `SIMEE_DISK_CACHE=fsync` has the devices simee boots keep what they synced (#5618).
