---
kind: fixed
---
`cargo install simee` builds the same program as the release archives (#5160): the published crate left out its build
script. Without it the program could stop at launch on an Intel Mac ("no LC_RPATH's found") and started more slowly on
Apple silicon.
