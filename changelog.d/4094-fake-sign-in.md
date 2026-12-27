---
kind: added
---
A prototype can sign a user in with a built-in fake identity provider, on Android and on iOS simulators: `auth.signIn` opens a chooser of
the spec's accounts, the session is stored encrypted on the device, survives a relaunch and expires, and `auth.signOut` or
`clear_storage` ends it. `prototype {action: simulate}` queues any sign-in result or error and ends a session with
`auth.sessionExpired`.
