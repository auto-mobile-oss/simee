---
kind: fixed
---
With TalkBack or VoiceOver on, `set_ui_state`, `share_sheet`, `notification` and iOS's `act {action: set_text}` press what they tap once, as `tap {selector}` does, instead of only moving the reader's focus; what can't be done then (a swipe the reader takes, as a reply to a notification on iOS 27 needs, a tap beside an iOS share sheet, `backend: stock` on Android) is refused with the reason (#6161).
