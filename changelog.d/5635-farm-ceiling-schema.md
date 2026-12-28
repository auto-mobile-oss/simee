---
kind: fixed
---
`farm_ceiling`'s published schemas fit what it takes and answers (#5635): `by_form_factor` is a map of form factor to limit in both. The result schema asked for a key named `name`, so a client that checks results refused every reply. The Python and Go clients have it as a map of names to numbers.
