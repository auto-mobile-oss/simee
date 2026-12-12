# xcui-debug captures

Real `XCUIApplication.debugDescription` dumps of the watchOS clock face (the Smart Stack and its
widget gallery), copied unchanged from AutoMobile's `test/fixtures/watch/` at commit
`70ee1eb20e`, where `provenance.jsonc` records them as captured on 2026-11-08 from an Apple Watch
Series 11 42mm simulator running watchOS 26.5 (187x223 points).

- `fixture-face-dump-smartstack.txt`: the Smart Stack before its widget renders text.
- `fixture-face-smartstack-after-reload.txt`: after a timeline reload (widget text `T28`).
- `fixture-face-smartstack-with-edit.txt`: the stack in edit-able state, an `Edit` button, and a
  `Window (Main), …` line the line pattern doesn't match.
- `fixture-face-smartstack-no-edit.txt`: the same screen without the `Edit` button.
- `fixture-face-gallery-long-apostrophe-row.txt`: the widget gallery with a row labeled
  `Jason's Probe`.
