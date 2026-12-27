---
kind: changed
---
`host_test` starts its test processes faster (#4718): Android's runtime maps the tests' dex and the Mac runtime's boot jar from their files instead of copying them into memory, and no longer checks every byte of the dex simee just made at each start. Classes are still verified when they are first used.
