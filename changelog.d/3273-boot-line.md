---
kind: fixed
---
A device's boot, and an image's golden being built, no longer miss that Android has started when the renderer's own output lands in the middle of `emu`'s log line (#3273). A golden's build could wait for its whole time limit then and fail.
