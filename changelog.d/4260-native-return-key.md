---
kind: fixed
---
`keyboard` and `ime_action` on Android (#4260): the native path's `return_key` is the focused
editor's action, as the stock path's is, so it is right for a keyboard in another language, one
that hides its keys from accessibility, and a field with its own action label.
