---
kind: changed
---
Closing an API connection cancels the `boot`, `boot_many`, `golden_ensure` or `session_open` still running on it, and the devices it started are shut down. A script that sends `boot` and hangs up without waiting for the reply loses its boot: keep the connection open until the reply arrives. Shutting down only the sending side (`nc -N`) is fine.
