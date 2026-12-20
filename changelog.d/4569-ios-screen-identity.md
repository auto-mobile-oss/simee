---
kind: added
---
iOS `observe` and `watch` frames and diffs carry `screen_identity` (#4569), AutoMobile's `IosScreenIdentity` read off the tree already read: the navigation title, selected tab, an alert, sheet or popover, the focused element and the keyboard, `high`, `medium` or `low`, `null` with no signal. Android's is now `{platform, source, confidence, key, components}` with the confidence as a word, and says in `help` and the docs that a stock `uiautomator` read can't know the pane title (#4596).
