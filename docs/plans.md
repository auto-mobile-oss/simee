# Running plans on a device

`plan_run`, `plan_status` and `plan_cancel` (#3339) run an AutoMobile plan on one device through
`sim-plan`'s executor. Every step is a call to the same method table a client uses, so the device
lease (`device_lease`) and the call trace apply to a step unchanged; `owner` goes with each call.

```
simee plan-run <device> plan.yaml --param name=value
simee plan-status <run>
simee plan-cancel <run>
```

- `plan` is a plan file's absolute path or the YAML itself. `screenshots` is `on_failure` (the
  default: a failed step saves an `observe` frame) or `never`.
- A step that names an element (`tapOn`, `waitFor`, `highlight`, a swipe's container) is resolved
  against a fresh `observe` by AutoMobile's resolver (#4459, #4456), `sim_core::selector`, on Android and
  iOS alike. A selector that matches nothing fails the step and names itself. See
  [Finding an element](#finding-an-element).
- `tapOn` and `sendKeys` look again every 100 ms until their element can be pressed, for 1.5 s, or for the step's
  `searchUntil: {duration}` in ms (100 to 12000), as AutoMobile does (#5122). An `optional` tap on something absent takes that long.
- `rotate` with an `orientation` on Android reads the screen once before the run, to tell a device built landscape (a tablet, a
  car) from one built portrait (#5121).
- `plan_run` blocks until the run ends (MCP runs it as a task). Give it a `run` name (lowercase
  letters, digits, `_`) and another connection can `plan_cancel` it: the step in progress finishes,
  then the run ends `canceled`. A `waitFor` in progress stops polling at once, and so does every
  read a step's call makes (a tap's alert check and settle wait can start the UI server, minutes in
  software mode): a call a cancel cuts is an `interrupted` step, never `passed`, whose error says
  whether the call was sent (`it was not sent` only when certain, else `may or may not have been
  sent`, with what the step's earlier calls and retries sent). A cancel before a tap's gesture stops
  the gesture. A run started by
  another process (the CLI) is reached through a `cancel` file beside its `record.json`.
- The record is kept in memory (the last 64 runs of a process) and in
  `<state dir>/broker/plans/<run>/record.json`, with each failure capture beside it
  (`step-<n>.capture.json`). A record file whose process is gone reads as `interrupted` and is never
  resumed. Each step's duration is the perf series `plan.<run>.step_ms`.
- `criticalSection` (#3536) is mapped and run by `sim-plan`'s runner, which splits a plan into one
  track per device: the devices that reach a section with the same `lock` wait at a barrier of
  `deviceCount` (or fail at its `timeout`, 30 s by default), then each runs the section's `steps`
  holding the lock, one at a time in arrival order. The tracks take turns on one thread, so a
  section never overlaps another and the plan's step order is kept where nothing waits. A step
  that fails inside a section lets the lock go and ends that device's track; the other tracks go on
  and the run ends `failed`. A section is not retried. The record's `section` has `wait_ms` and
  `hold_ms`. Until `plan_run` drives more than one device (below), a section with a `deviceCount`
  above 1 times out there.

## Finding an element

The rules are AutoMobile's `ElementResolver`, and since 2026-12-19 they are the default (owner
decision on #4459 and #4456). They change what existing plans match: see "Going back" below.

- **Text.** `text` (or `textAny`, any of a list) is compared with a node's text, content description,
  label and value. Quotes, dashes and the ellipsis are normalized (`Don't allow` finds `Don’t allow`,
  `Wi-Fi` finds `Wi‑Fi`), runs of whitespace are one space, and case is ignored. The exact tier goes
  first: if any node's text equals the query, only those nodes match; otherwise the nodes whose text
  contains it do (SystemUI's status bar clock, battery and signal are skipped there, as they are
  chrome). With nothing matching, an input field's hint (placeholder) is tried the same way.
  `contentDescription` reads the content description (on iOS, the label).
- **Keys that change the comparison**, beside the selector or inside it: `exactText: true` (equal
  text only, no contains; for `text`, not for the variants of `textAny`, which keep the contains
  step, as AutoMobile's `tapOn` does); `exactText` with no `text` (a lone `contentDescription` or `elementId`) is refused, while `exactText` with `textAny` is still accepted, `match: exact|contains|regex` (which wins over `exactText`),
  `caseSensitive: true`. `match: regex` is
  Rust's `regex` syntax (no look-around or back-references), case-insensitive unless `caseSensitive`;
  a bad expression fails the step with the reason.
- **Ids.** `elementId` (also `id`, `resourceId`) is the full resource id or identifier, else its short
  name after `:id/`, and is case-sensitive. `testTag` is two tiers (AutoMobile's `matchTestTag`): the
  nodes that carry that tag (an Android `test-tag`, an iOS identifier) alone; only when none does, the
  nodes with no tag of their own whose resource id is exactly the tag (Compose with
  `testTagsAsResourceId` reports a tag as the resource id alone). It is exact and case-sensitive:
  `match` and `caseSensitive` don't change it, and no mode skips the tag. `className` is the whole
  platform class. A selector may combine an id with a text; every key must hold. A selector takes one
  of `text`, `textAny` and `contentDescription`.
- **Only what is on screen counts**: a node with no area, one past the display's edge, or one the Android
  reader doesn't flag `visible_to_user` is skipped, so a duplicate scrolled away neither wins nor makes
  the selector ambiguous.
- **The soft keyboard is not the app** (#5106). A `text`, `textAny` or `contentDescription` finds what the app shows,
  never a key that says the same: on Android the keyboard's own elements aren't looked at, on iOS (as in AutoMobile)
  only when nothing in the app matches. An `elementId`, a `testTag` or a `container` in the keyboard still reaches its
  keys. A tap whose text only a key has fails and says so: use `inputText` or `pressKey`.
- **Which match.** The candidates are ranked: the topmost window, then (for a tap) the clickable
  ones, then the smaller box, then reading order. The step takes the best one; `index` takes the nth in
  that order; `selectionStrategy: unique` fails, listing up to five candidates, unless exactly one
  matches (on iOS a copy of a row the read lists twice isn't a match, and a clickable cell with the content
  (same identifier) and the unclickable text with no identifier of its own nested under it under one label counts
  once, docs/observe.md "Elements the read lists twice"). `container` confines the search to what is under the node it selects.
  `selectionStrategy: random` is refused by name; a key the selector doesn't know fails the step
  naming it.
- **The element beside another** (#4456): `sibling: true` beside `text`, `textAny` or `elementId`, as
  AutoMobile's `tapOn` takes it, means the first clickable element in the same row as the match, in reading
  order: the checkbox next to a label. The match's text compares by contains alone there, `index` counts the
  row's clickable elements, and `exactText`, `selectionStrategy: unique` and other selector keys are refused.
  `sibling: {<selector>}` names the anchor itself, and the step's own keys say which element beside it
  (`elementId: remove` with `sibling: {text: Email}`); with no keys of its own it is what is clickable. The row
  is the nearest ancestor of the anchor that holds a match outside the anchor. A list, grid, pager or scroll
  view ends the climb, one nested in the row isn't searched, and `container` bounds both. With nothing there
  the step fails as for no match.
- **Taps go to the clickable owner.** A tap lands on the center of the nearest clickable ancestor of
  the node found (or the node itself): Android's `clickable` or `checkable` flag, a `click` action,
  and on iOS a button, link, switch, checkbox, radio or tab. A switch row's own text, which iOS lists as a
  button of the same name inside the switch, is the switch. Two labels of one row are one candidate.
  On iOS, a label with no clickable owner that AutoMobile gives to a switch, checkbox, radio or slider
  (the text drawn right before one that has no label of its own, or sits in no labeled node; a text
  right after it is that control's trailing label and labels no later one) is tapped at that control
  (#4452). A label with no owner at all is tapped where it is. `waitFor` and `highlight` use the node
  itself, not its owner. On iOS only the nodes a person can see count: a row scrolled out of the list
  or scroll view that holds it (its box wholly outside it) is not found, a row partly in it is (#4508). Where inside the box the tap lands is #4460's: the visible part of the node, off the keyboard and any window over it, on iOS too (#5107).
- **A covered node names its cover** (#4527). On Android, a `tapOn` whose selector finds nothing a person
  can see, but names a node that a dialog or an overlay app hides entirely, fails with the covering
  window (its kind, package and title, and where it is) instead of `no element matches`. The node is
  looked for among the nodes the frame holds but doesn't show, and among what an AutoMobile view
  dropped as `covered`; a selector that names nothing at all is still `no element matches`, and so
  is a `waitFor` that looks (a covered node isn't there to see).
  The stock `uiautomator` dump on API 36 reads the active window only, so a window under a dialog is
  not in the frame to find: a `tapOn` that misses there answers `no element matches in the window on top,
  <the window>: a uiautomator dump reads only that window, so a window under it isn't searched`. The
  native reader lists every window and is not affected.
- **Going back.** `exact: true` on `plan_run` or `plan_suite` (`simee plan-run --exact`) looks every
  selector up as plans did before: the first node in reading order, topmost window first, whose own
  text or id equals the selector's, case-sensitively and as written (`text` reads label, value and
  native text; `contentDescription` the description and label; an id the full id or its short name),
  with nodes off screen counted, no ranking, and a tap on the node itself rather than its clickable owner.
  Every key must hold, as the old lookup took them: `text` with `contentDescription`, or with `textAny`
  (one of its texts), narrow one another (the default takes one of the three). That lookup has no
  `container`, `sibling`, `index`, `selectionStrategy: unique`, `match: contains` or `match: regex`, so a step that
  uses one fails naming it; `selectionStrategy: first`, what it does anyway, is accepted. One step alone can
  say `exactText: true` and `caseSensitive: true`, which tighten the new comparison and leave the rest of it on.
- **`textAny`** tries its texts in order, each with its own exact-then-contains tiers, and the first
  one that finds anything decides (AutoMobile's `tapOn`); it doesn't pool them.
- **A hint** (a placeholder) names an input field when no text matches: an Android `editable` node or
  text field, an iOS text field. No other node's hint counts.
- **`preTapStability: true`** on a `tapOn` (#4561, AutoMobile's option of that name; Android only)
  reads the element again before the tap until two reads in a row agree on its bounds (every edge
  within 3 px), then taps the center of the visible part in the last frame, with the same covered-window
  checks as a plain tap. The step's own look is not one of the two reads. It polls 150 ms apart for
  2.5 s of reading and at least 8 reads (both), raised to 10 s and 32 reads while a progress bar or
  shimmer shows; a run of agreeing reads at the deadline gets two more reads to finish. Each read
  after the first gets 800 ms (AutoMobile's refresh timeout) on the native reader; a read that runs
  out is a failed read, and 12 in a row end it. A target that is gone, covered or moving at the end
  fails the step and sends no tap (never the coordinates of the first look); one whose resource id
  changes between reads fails as a stale target. A cancel stops it, whenever it comes, as `canceled`
  with no tap sent. A `doubleTap` waits before its first tap only, so the two stay inside the
  double-tap window (and the runner puts 100 ms between them, below). As in AutoMobile the key is read on Android only: on iOS, and on a tap at `x`
  and `y` (another tool there, which doesn't take it), it is listed among the step's ignored keys
  and the tap goes as it would without it. With the option absent the step reads once and taps, as before.
- **`ensureTap: true`** on a `tapOn` (#4630, AutoMobile's option of that name; Android only) is
  `preTapStability: true` and `retryIfNoChange: true` together, and it wins over both: a step that sets
  either to `false` beside it gets both on, as in AutoMobile, and the two keys are read, not ignored.
  `ensureTap: false` is as if absent: `preTapStability` and `retryIfNoChange` stand as written. Like
  `preTapStability`, the keys are not read on iOS or on a tap at `x` and `y`: they are listed among the
  step's ignored keys and the tap goes as it would without them.
- **After `launchApp` and a swipe** (#4982) the runner waits as AutoMobile does, so the next step doesn't act on the
  screen before it: a launch until a window of the app is on screen (5 s at most), then either until two reads 150 ms
  apart agree (2.5 s at most). A wait that runs out doesn't fail the step. It costs about 0.4 s on a still screen. The
  run's `wait_settled` sets the limit of the second wait, and `wait_settled: false` turns both off.
- **`ensureChecked: true`** or `false` on a `tapOn` with a selector (#5109, both platforms) is `tap`'s `ensure_checked`: the
  toggle is read, tapped only when it is in the other state, and read again; a toggle that didn't flip fails the step.
  `preTapStability`, `ensureTap` and `retryIfNoChange` are not read beside it (a second tap would flip it back) and are
  listed as ignored; the call's `retry_if_no_change` skips such a tap. It isn't read on a tap at `x` and `y`, a `doubleTap`
  or a `longPress`, and a run with `exact: true` refuses it.
- **Ignored keys are in the record** (#5109): a step's `ignored` lists its parameters nothing read; it is absent when there are none.
- **`retryIfNoChange: true`** on its own (#4639; Android, a selector) is read as AutoMobile reads it
  (`TapExecution.ts:788-789`), without `ensureTap`: the retry and no wait for stability. The retry is `tap`'s
  `retry_if_no_change`, and it follows AutoMobile's rules, which `sim_core::act_retry` holds in one place
  (file and line are of `kaeawc/auto-mobile` at `cd44d9a9`, `src/features/action/`):

  | Rule | AutoMobile | simee |
  |---|---|---|
  | when it judges | one read 300 ms after the tap (`androidGhostTapRetry.ts:11,29`), a screen that changes later is unchanged | the same, with `wait_settled` too: the wait runs after the last tap sent and its first read is the judging read |
  | how long the read may take | 1500 ms (`:12,33`) | 1500 ms on the native reader (`with_answer_limit`); a read that runs out is no retry, never a failed tap (`stock` reads can't be bounded). The answer's `retry.error` says why the tap wasn't judged, and a `wait_settled` the caller asked for reads on its own inside its own timeout (the cut read's time counts against it), so a slow read doesn't end the wait (#4657) |
  | what it compares with | the hierarchy the target came from (`TapExecution.ts:788-790`) | the frame the step found the target in (the last read of the stability loop, or the step's own look); a tap at a point has none and reads just before the tap (see below) |
  | unreadable, cut, no fingerprint | no retry (`androidGhostTapRetry.ts:51-57`, `tapGhostRetryProbe.ts:50-60`) | no retry |
  | changed | no retry (`:58-60`) | no retry, and so a target that is gone or moved is never tapped at its old place |
  | the retry | one, 100 ms later (`TapGestureDispatcher.ts:597`), at the old point when it is still on the target (`:574-590`) | one, 100 ms later, at the same point (an unchanged tree has the element where it was) |
  | double tap | the whole action again (`TapExecution.ts:804`) | the pair again, both taps 100 ms apart, and never one tap of it |
  | Android XR | no retry: its taps are node clicks (`tapGhostRetryProbe.ts:34-39`) | retried: simee's taps on an XR device are touches (display socket or `adb input`), never node clicks, so an unchanged tree means the touch missed |
  | cancel | | after the tap, sends nothing more and says the tap was sent |

  A `longPress` keeps its hold on the retry. A `doubleTap` takes the wait before its first tap; with the
  retry on (`ensureTap`, `retryIfNoChange`, or the call's `retry_if_no_change`) the runner takes the frame
  the first element was found in as the screen before the pair (one read when the lookup left none), sends the pair, judges it 300 ms after its second tap, and sends the pair again when it is
  unchanged, then waits. A pair whose first or second tap failed is not judged. The step reads the screen
  once between its two taps to find the element again, as it always did.

  The two taps of a pair, the step's first and the one sent again, are 100 ms apart (`sim_core::act_retry::DOUBLE_TAP_GAP_MS`, #4655):
  Android's `GestureDetector` takes a second down less than 40 ms after the first up for another single tap,
  and none after 300 ms is a double tap either. AutoMobile spaces them 200 ms start to start
  (`tapAtGesture.ts:8`). The 100 ms is counted from the end of the first tap on the run's clock, less what has
  passed already (the element lookup between the taps, a slow first call), so the wait never pushes the second
  tap past the window, and a cancel during it sends no second tap. Android only: iOS plan taps go through
  HID with a lookup of their own between them and UIKit's double tap has no minimum gap; I did not measure an
  iOS pair on a device.

  What it compares with (#4649): AutoMobile hashes the hierarchy the target was found in, which can be older
  than the tap (it answers "changed", so no retry, when the screen moved between the two). `plan_run` hands
  `tap` that frame in-process (`act_around::Found`, a thread-local; no parameter): the last frame of the
  stability loop, else the step's own look, fingerprinted by `sim_core::act_retry::fingerprint_of`, the
  function the judging read goes through. The read before the tap is skipped. Frames of different paths
  never fingerprint alike, so the frame is used only when the judging read goes by its path: the reader's
  frame for `backend: native` and `auto`, a `uiautomator` frame for `stock` and for `auto` on a device whose
  reader can't start. A frame viewed or supplemented (`view`, `supplement`) is not the reader's tree and is
  not used (`plan_run` asks for neither today). When none can be used, or the judging read ends up on the
  other path (`auto` and a reader that came up between), the read before the tap stays, or the answer says
  `unavailable` with the reason, never a silent "changed". A plain `tap` at a point has no such frame and
  reads before the tap as it did. Checked on an API 36 emulator (2026-12-23): a list that filled between
  the lookup and the tap is `changed` and not tapped again, where a read just before the tap called the same
  screen `unchanged` and tapped twice.
- Scrolling until an element shows is `lookFor`, below.

## Scrolling until an element shows: `lookFor` (#4461, #4456)

A `swipeOn` or `scroll` step with `lookFor` swipes until the element it names shows, as AutoMobile's
scroll search does, on Android and on iOS through the same step (`sim_core::selector::scroll_search`).

```yaml
- tool: swipeOn
  direction: up                  # the way the finger goes; `scroll` takes the way the content goes
  lookFor:
    text: Privacy                # any selector: AutoMobile's matching, `exact: true` for the old one
    maxTime: 20000               # ms, default 15000
    maxSwipes: 30                # default: none (a step's own `maxSwipes` is the fallback)
    maxUnchangedSwipes: 2        # swipes in a row that move nothing before an end, default 2
- tool: tapOn
  text: Privacy
```

- **Already there.** If the element shows at the start, no swipe goes out. It shows when its center is
  inside the scroll container: a title under a toolbar, or a row half behind a tab bar, doesn't count.
- **The container** is the node `container` selects, else the innermost scrollable holding the
  screen's center that scrolls along `direction` (an Android `scrollable` node or `scroll` action, an
  iOS list or scroll view; a horizontal class is passed over for a vertical swipe; one the size of the
  screen is the last choice), else the screen. It is chosen again on every settled frame.
- **A swipe** covers 75% of the container from its center, 600 ms for a `swipe` (a `scroll` has no
  fling), then the search waits for the screen to settle (two reads 150 ms apart that agree, at most
  1.5 s) and looks again.
- **The end of the list** is a swipe that moved nothing: the screen reads as before, or the items
  inside the container sit where they sat, however the chrome outside it changed (a clock). After
  `maxUnchangedSwipes` of them in a row the search sweeps the other way with half-container swipes, at
  most twice the swipes that moved plus `maxUnchangedSwipes`, and while the time left covers one
  more. A swipe the device refuses is tried again once; two in a row fail the step.
- **The answer** of a found element is `{found, element: {x, y, width, height, text?, id?}, swipes,
  moved_swipes, reached_end, elapsed_ms}`, and the record shows one call with `swipes`. A miss fails
  the step, saying `reached end of container in both directions` when both ways ended, or `not found
  after scrolling for ...ms` with the limit that stopped it; `retries` and `optional` apply.
- **Cancel.** `plan_cancel` is read between swipes. The run ends `canceled`, and the step says how
  many swipes went out, because the screen has scrolled.
- A `${param}` works in a step's selector and `waitFor`, and in `lookFor`, `container` and `direction`. `exact: true` brings the old
  comparison to `lookFor` too; its nodes off screen still have to scroll into the container.

Without `lookFor` a `swipeOn` or `scroll` is one gesture across 80% of the same container, the `container` named or the
scrollable that direction moves (#5123). `autoTarget: false` crosses the screen instead, less the system bars, as `swipeOnScreen` does.

Not done: AutoMobile's web-view scroll into view, overlay and system-inset handling, and
its accessibility focus on the target; `lookFor` on a plan's other devices.

## A folder of plans, for CI (#4118)

`plan_suite` runs every plan in a directory on one device, in the order of their paths, and answers
one report. `plan_list` names what it would run. Over the CLI, `plan-run` given a directory is the
suite:

```
simee plan-list plans/ --recursive
simee plan-run emulator-5554 plans/ --recursive --filter smoke --report plan-report.jsonl
```

- `.yaml` and `.yml` files count; a name starting with `_` or `.` is a fragment for `include:` and
  is left out. `recursive` reads the subdirectories; `filter` keeps the paths containing its text.
  A directory with no plan, or none matching, is refused: an empty suite is not a pass.
- Each plan is a `plan_run` named `<suite>_<nnn>` (`suite` names it), so its record and failure
  captures are where `plan_status` reads them. `params` and `screenshots` go to every plan.
- A failing plan doesn't stop the rest; `fail_fast` stops at the first one and the others are
  `not_run`. A plan that can't be read or mapped is an `error`; a canceled plan stops the suite.
- Each result has the plan's path, `name`, `status` (`passed`, `skipped`, `failed`, `canceled`,
  `interrupted`, `error`, `not_run`), `duration_ms` and `record` (the path of its `record.json`).
- The report is the call's answer, and is kept as `report.json` and `report.jsonl` (a line per plan
  and a last `summary` line) under `<state dir>/broker/plan-suites/<suite>/`; `--report <file>`
  writes the lines where CI keeps its artifacts.
- The exit code is 0 when every plan passed or was skipped (a plan whose `requires:` the device
  doesn't meet), 1 when any plan failed, errored, was canceled or was left out. Stderr has the
  command that reruns each plan that didn't pass, with its `secretParameters` left out.

A CI job (a macOS runner with an emulator or simulator booted):

```yaml
- name: Run the plans
  run: simee plan-run "$DEVICE" plans/ --recursive --report plan-report.jsonl
- name: Keep the report
  if: always()
  uses: actions/upload-artifact@v4
  with:
    name: plan-report
    path: plan-report.jsonl
```

A failure prints, for example, `rerun: simee plan-run emulator-5554 /work/plans/login.yaml`, to
paste on a laptop. Not yet: plans running in parallel on several devices.

## Past runs (#4777)

`plan_runs` lists the runs this host kept, and says what they add up to:

```
simee plan-runs --plan login --days 7
simee plan-runs --status failed --limit 20
```

- `runs` are the newest first, each with its status, time, device and the step that failed it.
  `latest` keeps each plan's newest run, `status` the runs that ended so, `order: asc` turns the list.
- `plans` has each plan's and each step's `average_ms`, `deviation_ms`, `pass_rate` and last run. Times
  are of the runs that passed, since a failed one ends early or waits out a timeout. A canceled,
  interrupted or skipped run counts in `runs` and in neither side of the pass rate.
- `failures` groups the failed runs by plan, step and error. Numbers in the error don't matter:
  `within 14998 ms` and `within 15000 ms` are one failure.
- `days` (30) goes by when a run started. A step is the same one while its place, tool and label are.

The runs are `plan_run`'s records under `<state dir>/broker/plans/`; delete a run's directory to
forget it.

## Recording calls as a plan (#4783)

`record_calls` keeps the calls made on a device and answers them as a plan, AutoMobile's
`recordToolCalls`. The calls go through a process that outlives them (`simee serve`, `simee mcp`):

```
simee record-calls <device> begin --name login
simee tap <device> --on "Sign in"            # and whatever else the plan should do
simee record-calls <device> end -o login.yaml
simee plan-run <another device> login.yaml
```

- A call that worked and changed the device is a step. So is `wait_for` an element; other reads are
  not. A call made by another call (a plan's own steps) is not.
- An element's selector is kept, after an `observe` step that waits for it: 5 s, or the call's
  `search_ms` when that is longer.
- A `tap` or `swipe` at a point is a `tapAt` or `swipeAt` with `coordinateSpace: normalized`, a
  fraction of the screen as it was turned. Prefer a selector: the same fraction of another screen can
  hold something else.
- `warnings` name each call a plan has no step for (`location`, `install`, `drag_and_drop`, ...) and
  each option its step can't hold, so a replay does without them.
- Typed text is in the plan as it was typed. Before you share a plan, put a `${placeholder}` in place
  of a password and name it in `secretParameters`.
- A recording lives in memory: 2000 steps at most, and gone when the process exits.

`plan_run` runs `tapAt` (`tap`, `doubleTap`, `longPress` with `durationMs`) and `swipeAt` whoever wrote
them. Their `coordinateSpace` is `absolute` (Android's pixels, iOS's points, the default), `normalized`
(0 to 1) or `percent`.

## Checking the screen after each step (#5476)

A replay can also check that each step leaves the screen the recording saw, so a recording can stand as a regression test:

```
simee record-calls <device> begin --name login --screens login.screens
simee tap <device> --on "Sign in"
simee record-calls <device> end -o login.yaml
simee plan-run <device> login.yaml --screens login.screens         # exit 0, 1 or 4
simee plan-run <device> login.yaml --write-screens login.screens   # accept what the app shows now
```

`--write-screens` makes the folder for any plan, recorded or written by hand, and changes it only when the plan passes.
In the API they are `screens` (the folder's absolute path) and `screens_mode: check|write` of `plan_run`, and `screens` of `record_calls`.

- **What is compared** is the elements on screen, by role, id, text, value, check mark and whether they are enabled, and which windows are open. Not
  compared: pixels, positions, order, the status and navigation bars and the keyboard. A screen of another size can show more rows of a list, so check on
  the kind of device you recorded on.
- **How long.** After a step the check reads the screen until it is the recorded one, 5 s at most. A step that names an element still waits as it did.
- **What fails.** The first step whose screen differs ends the run `failed`. `error` says what was expected and what was there. The record has
  `diverged_step` (from 1), and the step's `divergence` has `missing`, `unexpected`, `changed`, and the pictures `expected_screenshot` and `found_screenshot`.
- **Exit codes** of `simee plan-run`: 4 when a screen differs, 1 when a step couldn't run or its screen couldn't be read, 0 when the plan passed.
- **Text that changes on its own.** Add rules to `ignore` in the folder's `screens.json`; writing the screens again keeps them. Every key of a rule has to
  match. The element must still be there, unless the rule has `element: true`:

  ```json
  "ignore": [
    {"id": "com.example:id/clock"},
    {"text": "\\d+ minutes ago"},
    {"id": "com.example:id/banner", "element": true}
  ]
  ```

  `text` is a regular expression for the whole text. A screen that never holds still while it is written is named in `warnings`.
- **A plan edited since** is refused before anything is sent when a step's tool isn't the recorded one.
- **Secrets.** The values of `secretParameters` are `[redacted]` on both sides, and a plan that has some keeps no pictures. A recording by `record-calls`
  knows no secrets: its folder has what the screen showed.
- **Not covered:** the steps inside a `criticalSection`, a directory of plans (run each with its own folder), and what a person touches
  (`--touches`; write the screens with `plan-run` afterwards).

## Conditions, included plans and requirements (#4117)

Three keys let one plan cover a phone and a tablet and keep its login steps in one place. `sim-plan`
reads them; `plan_run` fills in the device's facts from the `devices` list.

**`when:`** on a step runs it only when every key it names holds. `platform` (`android`, `ios`,
`tvos`, `visionos`, `watchos`) and `formFactor` (`phone`, `tablet`, `foldable`, `watch`, `tv`,
`auto`, `vision`) take a name or a list and match the device the run drives. `contains` and
`notContains` are `expect`'s literal checks, read against the output of the step that ran before on
that device. A `when:` with `steps:` and no `tool` is a group: each nested step takes its condition
(groups nest, each condition has to hold). A step under a false condition sends no call and is
recorded `skipped` with a `skip_reason`; a fact the run doesn't know counts as false.

```yaml
steps:
  - tool: launchApp
    appId: com.example.app
  - when: { platform: ios, formFactor: [tablet, foldable] }
    steps:
      - tool: tapOn
        text: Sidebar
      - tool: tapOn
        text: Inbox
  - tool: tapOn
    text: Dismiss
    when: { contains: Welcome back }
```

**`expectations:`** on a step are checked after its calls: `elementVisible` and `elementAbsent` with a
`selector`, `textEquals` and `textContains` with the expected `text` and an optional `selector` that narrows it,
each waiting up to `timeoutMs` (default 5000). The texts are what an element shows, never its description: `textEquals` is
the whole text in its own case, `textContains` a part of it in any case (#5120). A type outside these is recorded as not evaluated and the step goes on, as in
AutoMobile. `waitFor` takes `absent: {<selector>}` to wait for an element to go.

The run's parameters fill `${name}` in a call's strings, in `expect`, in `expectations` and in the
texts of `when`. A `${name}` the run has no value for fails the step it is in, naming it, before
anything is sent to the device.

A value that is only a placeholder takes the type its key needs (#5124): `x: ${x}`, `index: ${i}` and `timeoutMs: ${ms}` become
numbers, `exactText: ${strict}` true or false, and a step's `retries` and `optional` do so too. A placeholder also stands bare inside `{...}` and `[...]`: `selector: {text: ${label}}`.

**`include:`** puts another plan's steps in place of the step. The path is relative to the including
plan's directory, `params` fill the `${name}` placeholders of the included steps (a name it doesn't
give stays for the run's own parameters), and a `when:` on the include guards everything it brings.
The included plan's `secretParameters` join the including plan's. An included step may name a
`device` only if the including plan declares it. Each step of the record says which file it came from
(`source`).

```yaml
steps:
  - include: flows/login.yaml
    params: { user: ada }
```

Reading is confined to the plan's directory: with `plan_run`, `plan` must be a file path, and its
includes are read from its directory and below. An absolute path, a `..` that climbs out of the root
and a symlink whose target is outside it are refused, as is a cycle (the error shows the chain,
`a.yaml -> b.yaml -> a.yaml`), a file over 1 MiB and more than 8 levels of includes. Inline YAML has
no directory, so it can't include. In code, `Plan::load(root, file)` reads a plan with its includes
and `Plan::expand_includes` takes any `Loader`; `Plan::map` on an unexpanded plan names the
`include` step it can't map.

**`requires:`** says what the device must be, in `session_open`'s requirement model (`platform`,
`form_factor`, `sub_platform`, `hardware`, `os`; `formFactor` and `subPlatform` are accepted too).
A device that doesn't satisfy it gets a run that ends `skipped`, with no steps and the reason in
`error`, not a failure. In an included plan it skips only the steps that plan brought.

```yaml
name: tablet-only
requires:
  platform: android
  form_factor: tablet
  os: { minimum: "14" }
steps:
  - tool: tapOn
    text: Sidebar
```

`plan_run` knows a device's platform, form factor, device type and OS release (its runtime's: an Android image's from its API level) from the device list;
a requirement or condition that names a fact the list lacks is not met. `criticalSection` steps take
`when:` themselves (a skipped section is recorded `skipped` and doesn't join its barrier), but a
group can't hold one.

Not yet: a step naming a plan `device` label (a plan runs on the one device the call names),
and `{session}` (#2465).
