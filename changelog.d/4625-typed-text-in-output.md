---
kind: security
---
Typed text no longer reaches errors, the audit log or plan run records (#4625): a key error says `character 3 has no key on the US layout` instead of quoting the character; `settings` `value`, `notification_post` `text` and `title`, `audio_synthesize` `text`, a `key`'s `usage`, `content`, `intent` and `launch` extras, `db_query` and `db_exec` `params`, `network_release` `edit`, `sdk_request` `payload` and `plan_run`'s `params` and inline plan join the redacted arguments (redaction rules version 8), a plan run record redacts them all with the same list, and the old selector lookup no longer matches a password field by its masked value.
