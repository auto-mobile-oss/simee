---
kind: added
---

A `network_mock` rule can fail a request with a timeout or a TLS failure (`fail`), and any rule can end after `limit` requests or `duration_s` seconds, so a test can fail twice and then recover; `network_mocks` counts each rule's hits (#4769).
