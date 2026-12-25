---
kind: fixed
---
`prototype` `patch` of `/state` works right after `show`; it failed with `baseRevision is required`. A patch that meets a value the user changed says what it is now, and the next patch can be built on it.
