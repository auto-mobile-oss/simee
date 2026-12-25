---
kind: fixed
---
`prototype` `patch` of `/state` works right after `show`; it failed with `baseRevision is required`. When the user changed any value since the revision the patch was built on, the patch is refused, says every value that changed, and the next patch can be built on that. A key in secure storage, which the device never reads back, is refused once and named.
