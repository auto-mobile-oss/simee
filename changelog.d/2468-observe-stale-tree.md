---
kind: fixed
---
Android: `observe` no longer keeps answering the screen before the last navigation. The framework's
node cache could hold a tree read while a busy app was still updating, until the reader restarted;
each read now starts from the app's current tree. (#2468)
