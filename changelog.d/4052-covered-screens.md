---
kind: fixed
---
iOS prototypes: a screen covered by a pushed one, a closed drawer and an off-screen pager page are no longer listed on top of what shows, which made simee and XCUITest refuse taps, and a button alone in a row with a spacer has its own box, not the row's, so a tap no longer lands beside it. An app made by `prototype-stamp` has its icon on an iPad, where it was blank. simee no longer refuses to tap a SwiftUI text field, a button beside a spacer, or what is near the top of an app on a folded iPhone Duo, as covered (#4052).
