---
kind: fixed
---
`ime_action` on Android (#4739): the native path presses the keyboard's own action key, or Enter when the
keyboard shows no keys, so the app's `OnEditorActionListener` gets the field's action id. It got 0 before, and an
app that checks for search, go, send, next or done ignored the call.
