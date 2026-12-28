---
kind: fixed
---
iOS `clipboard_get`: a copied link (Safari's share sheet > Copy) read as an empty clipboard. The answer now has the link in `url` (native backend), and `types` names whatever the clipboard holds besides plain text, on both backends.
