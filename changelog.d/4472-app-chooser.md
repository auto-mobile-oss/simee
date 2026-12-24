---
kind: added
---
Android's app chooser is a `system_alert` of kind `chooser`, told by its ids in any language: `press` takes an app's name,
then Just once or Always. `open_url` takes `bundle_id` on Android to open the link in that app past any chooser, and
`accept_prompt` on iOS to answer "Open in ...?" (#4472).
