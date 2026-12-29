---
kind: fixed
---
`host_app` and `host_test` leave no folder behind in the system's temporary folder (#5573): one that the app had made read-only stayed, often
with hundreds of megabytes in it, and so did the folder of a simee that was killed. The next run removes those.
