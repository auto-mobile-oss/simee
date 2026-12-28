---
kind: added
---
The Python and Go clients find simee, install it when asked (`install`, checked against the release's SHA-256) and start it, with every directory it uses named by the caller (`install_dir`, `state_dir`, `cache_dir`, ...). Connecting never downloads anything by itself, and a running server that uses other directories is a typed error. Installing works from this release on (#5622).
