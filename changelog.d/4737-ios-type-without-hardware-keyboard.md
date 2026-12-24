---
kind: fixed
---
iOS `type` with the hardware keyboard off (#4737): accented and other non-ASCII text is no longer
lost, and `clear` empties the field instead of deleting one character. iOS ignores Cmd+V and Cmd+A
in that mode, so simee connects the hardware keyboard for the call, disconnects it again and says so
in the answer's `hardware_keyboard`. `select` and `act`'s `set_text`, `append_text` and `clear_text`
do the same.
