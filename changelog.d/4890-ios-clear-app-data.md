---
kind: fixed
---
A plan's `launchApp` with `clearAppData: true` works on iOS simulators, and `clear_container` takes a `bundle_id` there: the app stops, its data goes, its permissions stay (#4890).
