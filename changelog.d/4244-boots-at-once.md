---
kind: added
---
`farm_ceiling` takes `android_boots` and `ios_boots`: at most that many boots of a platform in progress at once, counted across every simee process of the user. A boot past the cap waits or is refused as its `admission` says, and `farm_status` lists the boots in progress (#4244).
