---
kind: fixed
---
Android's `notification` finds a notification by what the shade draws for it (#5637): `contains` also matches a big text, an inbox's lines, a conversation's title, and its messages and senders, so an app whose own title and text only say "1 new update" can be found, tapped and dismissed by its sender or body. `notifications` lists them as `big_text`, `lines`, `conversation_title` and `entries: [{sender, text}]`, and the "no notification matches" error names them. A notification whose text has several lines no longer cuts the list short.
