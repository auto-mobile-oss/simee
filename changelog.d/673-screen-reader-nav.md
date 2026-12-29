---
kind: added
---
TalkBack and VoiceOver can be driven as their users drive them: `screen_reader_nav` and `simee screen-reader on|off|next|prev|activate <device>` send the reader's own gestures (activate on iOS is an accessibility action, with the double tap where an app refuses it), wait for its focus to move, and answer the element it is on and what the reader says of it; the desktop's Accessibility pane has the same controls (#673).
