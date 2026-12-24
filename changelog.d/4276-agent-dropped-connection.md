---
kind: fixed
---
Android (#4276): a native call right after a framework restart no longer loses its adb connection.
The guest, short of memory, failed adbd's large writes, so simee now keeps the payloads of commands
and guest-agent calls small (file transfers keep the large ones). A settings, `app_ops` or
`notification_policy` call whose connection still drops is sent once more when running it twice
changes nothing further; a notification post or an intent never is, and its error says it may have
run. A service the restarted framework hasn't published yet is waited for, up to 5 s.
