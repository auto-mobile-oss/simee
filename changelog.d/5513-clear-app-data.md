---
kind: added
---
`install {existing: <bundle id>, reset_data: true}` clears an installed app's data with no build, on Android and
iOS (#5513). Over MCP it asks for confirmation, except for an app the client's own open
session installed on that session's device.
