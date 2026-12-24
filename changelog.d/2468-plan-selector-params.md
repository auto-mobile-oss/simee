---
kind: fixed
---
`${name}` in a plan step's selector or `waitFor` is filled from `params`. Before, only a call's own
arguments and `swipeOn` were, so `tapOn: {text: "${user}"}` looked for that text. (#2468)
