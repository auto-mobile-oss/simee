---
kind: changed
---
On iOS, `clipboard_get`, `clipboard_set`, `add_media`, `cert_install` and `type`'s pasted text run
through CoreSimulator in process instead of `simctl` (#2535): a clipboard read takes about 8 ms
instead of 110 ms. `backend: stock` still runs `simctl`.
