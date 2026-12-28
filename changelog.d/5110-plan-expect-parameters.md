---
kind: fixed
---
`plan_run` fills `${name}` in a step's `expect` and `when` (#5110): they looked for the placeholder itself, so a `notContains` always held. A name with no value fails the step.
