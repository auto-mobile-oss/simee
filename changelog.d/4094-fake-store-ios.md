---
kind: added
---
The built-in fake store works in prototypes on iOS simulators too: `commerce.purchase` and `commerce.restore`, with purchases kept in the simulator's Keychain. A second `auth.signIn` right after the first is no longer refused with `too_many_in_flight` there.
