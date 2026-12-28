---
kind: added
---
`set_tool_enabled` in the MCP server (#4773): an agent turns tools or whole toolsets on or off for itself during a session and is told with `tools/list_changed`. `SIMEE_MCP_TOOLSETS` is now where a client starts, not a limit; a policy's `toolsets` and `SIMEE_MCP_DISABLED_TOOLS` still are, and disabling `set_tool_enabled` keeps the list fixed as before.
