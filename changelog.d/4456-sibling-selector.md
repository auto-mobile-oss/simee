---
kind: added
---
Plan selectors take AutoMobile's `sibling` (#4456): `tapOn` with `text: Email` and `sibling: true` taps the
clickable element in Email's row, and `sibling: {text: Email}` beside `elementId: remove` names which one. The
step was refused before. `container` written beside a `tapOn`'s `selector` now confines the search; it was
ignored, so the step could tap a match outside it.
