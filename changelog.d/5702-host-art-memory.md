---
kind: fixed
---
`host_app` and `host_test` on an Apple silicon Mac give memory back after a garbage collection (#5702): the runtime they install
is now `art-16.0.0_r4-2`. The one before filled freed memory with zeros, which kept all of it in use.
