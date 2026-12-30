---
kind: added
---
`prototype {action: simulate, event: "notifications.push", bundle_id}` sends a push to an app `prototype_stamp` made, also when it isn't running: the system shows the notification, a tap opens the app and runs `notifications.opened` with the push's data, and the answer says it was delivered as a notification (#4093).
