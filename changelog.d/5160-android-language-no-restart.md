---
kind: changed
---
Android: `locale` changes the device's language without restarting the framework, in well under a second instead of several, and open apps keep running, as when a person changes it in Settings. A script that relied on every app being stopped can `terminate` its app, or pass `backend: stock` for the restart (#5160).
