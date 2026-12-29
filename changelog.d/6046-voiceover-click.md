---
kind: fixed
---
With VoiceOver on, `act click` on an iOS control that refuses the accessibility action now presses it with VoiceOver's double tap (`gesture: double_tap`), or answers `accepted: false` with the reason when that can't be sent. It sent one tap, which only selects the control, and answered `accepted: true` (#6046).
