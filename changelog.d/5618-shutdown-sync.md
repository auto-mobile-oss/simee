---
kind: fixed
---
`simee shutdown` has an Android device write its files to its disks before it stops, for at most 5 s. A file written right before the shutdown was lost. `--no-sync` (API: `sync: false`) skips it (#5618).
