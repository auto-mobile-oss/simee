---
kind: fixed
---
`watch` with `view` or `display` (#4612): a caller blocked on a feed isn't woken with an empty diff because another caller's answer gave it a position, and an empty diff that merges several reads keeps the `causes` of all of them. A real change, or an event of a kind the caller asked for, still wakes it at once.
