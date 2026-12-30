---
kind: fixed
---
On x86_64 Linux, screenshots of an Android XR device no longer have black parts: simee's renderer (`simee-2026.12.31.1`) reads a color buffer only after the guest's drawing into it has ended. (#5445)
