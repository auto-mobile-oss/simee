---
kind: fixed
---
Android guests can no longer create a GPU resource under an ID that is still in use, or under ID 0. The renderer would free the first resource while its mapping stayed in the guest, so a hostile guest kernel could have reached memory the renderer had freed.
