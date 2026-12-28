---
kind: fixed
---
iPad: `observe` no longer takes 8 seconds the first time after `pointer` was used (#5277). It asked the daemon that draws the pointer for its tree, which never answers.
