---
kind: added
---
Prototypes made into Android apps with `prototype_stamp` can sign in to your own server with OAuth 2.0 and PKCE (#4094): an `auth` block with `provider: "oauth"` opens a Custom Tab, keeps the token on the device and sends it only to the origins in `tokenAudience`. iOS has no real sign-in yet.
