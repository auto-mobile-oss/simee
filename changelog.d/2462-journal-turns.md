---
kind: fixed
---
`journal_revert` and a lease's end put back a plain `rotate` on Android and every `rotate` on an iOS simulator (#2462):
the journal recorded only Android's rotation lock. An iPhone Duo's turn can't be read back, and the journal says so.
