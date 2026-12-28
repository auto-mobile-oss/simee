---
kind: added
---
MCP: a result over 64 KiB is kept as a file and answered with a summary and a `resource_link`, and a result that names a file on
simee's host (an exported recording, a crash report, a HAR) links to it, so a client on another machine reads both as
`simee://outputs/{id}`, whole or in ranges (#4774).
