---
kind: fixed
---
`session_close` no longer reports a clean release when `reset` answered `clean: false`: it returns
`clean`, and `reset_left` with what the reset couldn't put back. (#2465)
