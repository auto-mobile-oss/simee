---
kind: fixed
---
The iOS prototype agent (#4059): a map fitted to points on both sides of the 180th meridian shows them
instead of the whole globe; repeated maps and web views bind their row in marker taps and navigation
handlers; `notifications.dismissed` runs its handler, and `notifications.scheduledFired` does when the
notification fires with the app in front; upload bodies accept `generate`, `now` and `lastGenerated`;
battery readings keep updating when another prototype view stops; storage errors no longer log stored
values; and a channel step that fails changes nothing. Validation refuses `lastGenerated` in a platform
call's `onSuccess` or `onError` that generated nothing itself, which used to fail on the device. On
Android, a secure storage key is read twice before it is given up as unrecoverable.
