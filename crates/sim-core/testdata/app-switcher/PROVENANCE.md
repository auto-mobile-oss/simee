# app-switcher captures

Real `XCUIApplication.debugDescription` dumps of SpringBoard, copied unchanged from AutoMobile at
commit `70ee1eb20e` (`ios/control-proxy/Tests/CtrlProxyTests/Fixtures/recent-apps/`), with
AutoMobile's Apache-2.0 `LICENSE`. AutoMobile's other two recent-apps captures,
`test/fixtures/ios-app-switcher/ios27_2-ipad-stage-manager-strip-no-switcher.txt` and
`…-switcher-open.txt`, are byte-identical to the files of the same name here, so these 11 files are
all 13 captures. `foreground::tests::app_switcher_captures` checks each against the answer of
AutoMobile's TypeScript classifier (`src/features/observe/ios/AppSwitcherSnapshotClassifier.ts`).

iPhone (`isPad: false` in AutoMobile's tests):

- `ios26_5-safari-foreground-no-switcher.txt`, `ios27_0-safari-foreground-no-switcher.txt`: Safari
  in front; SpringBoard keeps a full-size card behind it. Not the switcher.
- `ios26_5-safari-switcher-open.txt`, `ios27_0-safari-switcher-open.txt`: the App Switcher, scaled
  cards. The switcher.
- `ios27_0-home-screen-no-switcher.txt`: the home screen. Not the switcher.

iPad, iOS 27.2:

- `ios27_2-ipad-stage-manager-files-focused.txt`, `…-reminders-focused.txt`,
  `…-strip-no-switcher.txt`: Stage Manager with an app on stage and small strip cards (under 0.15
  of the content view's width) at its left. Not the switcher.
- `ios27_2-ipad-stage-manager-switcher-open.txt`: the switcher opened in Stage Manager; the strip
  cards move partly off screen. The switcher.
- `ios27_2-ipad-windowed-files-floating-focused.txt`: a floating Files window in front. Not the
  switcher, but its scaled card has no value and AutoMobile's TypeScript classifier reads it as the
  switcher; its Swift twin's iPad-only rule (a card with no value is a live window), which
  `app_switcher` applies when told the device is a tablet, tells them apart (#3747).
- `ios27_2-ipad-windowed-files-parked-after-home.txt`: Home parked the Files window, whose scaled
  card reports `value: Stashed`. Not the switcher.

## simee's own helper (#3747)

`axserver-*.json` are the in-device accessibility helper's answers to one `observe` request
(`{"op":"observe","springboard":<pid>}`), unchanged, read by simee's helper on an iPad Pro 13-inch
(M5) simulator, iOS 27.2 (24B8117), portrait, Multitasking set to Windowed Apps, on 2026-12-12.
They hold only the simulator's own UI (no account, no files). simee's, under its Apache-2.0 license.

- `axserver-ios27_2-ipad-windowed-files-floating.json`: Files in a floating window (resized from
  its corner) in front. SpringBoard's card for it is scaled (416x589 points in a 1032x1376 content
  view) and has no value. Not the switcher.
- `axserver-ios27_2-ipad-windowed-switcher-open.json`: the App Switcher opened over that window
  (a swipe up from the bottom edge, held). Files' card in front reads `value: Active`; Settings'
  card beside it, partly off screen, has no value. The switcher.

### From the Home Screen, and in Full Screen Apps (#3911)

Read the same way, on a fresh iPad Pro 13-inch (M5) simulator, iOS 27.2 (24B8117), portrait, on
2026-12-13, with Files and Settings opened first. Multitasking & Gestures was left at its default,
Windowed Apps, for the first two, then set to Full Screen Apps. The switcher was opened with a
swipe up from the bottom edge, held (`simee swipe --edge bottom --settle`). The two Home Screen
captures with the switcher closed were read on the second page (App Library side), so the first
page's News widget, with its third-party headlines, isn't in them. `simee foreground` gave the
`app_switcher` noted on each, and the screen agreed.

- `axserver-ios27_2-ipad-windowed-home.json`: Windowed Apps, Home pressed, the Home Screen. No
  card at all. `false`.
- `axserver-ios27_2-ipad-windowed-home-switcher-open.json`: the switcher opened from that Home
  Screen, no app in front. Both cards are scaled (308x411 points) and read `Active`. `true`.
- `axserver-ios27_2-ipad-fullscreen-files-front.json`: Full Screen Apps, Files in front, switcher
  closed (the control). Files' card is full size (1032x1376) and has no value. `false`.
- `axserver-ios27_2-ipad-fullscreen-switcher-open.json`: the switcher opened over Files. Both
  cards are scaled (310x413 points) and read `Active`. `true`.
- `axserver-ios27_2-ipad-fullscreen-home.json`: Full Screen Apps, the Home Screen. No card.
  `false`.
- `axserver-ios27_2-ipad-fullscreen-home-switcher-open.json`: the switcher opened from the Home
  Screen (its first page). Both cards scaled and `Active`. `true`.
