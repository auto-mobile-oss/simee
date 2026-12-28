---
kind: fixed
---
iOS `system_alert` reads only the alert when an app shows its own over a page: the page's title and
buttons are no longer listed or pressed as the alert's. A contacts prompt whose text mentions
locations is a `permission` alert, not a `location` one, and a privacy prompt's buttons are told
apart in every language (#2449).
