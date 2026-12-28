---
kind: fixed
---
A session whose emulator exited ends as soon as one of its calls finds the device gone (#2469). It stayed open, and its MCP session token kept working, until the idle window was over, and each further call restarted that window.
