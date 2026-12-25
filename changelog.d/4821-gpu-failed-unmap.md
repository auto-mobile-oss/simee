---
kind: fixed
---
`emu` keeps a GPU buffer's memory when the hypervisor fails to remove it from the guest, instead of freeing memory the guest can still reach (found with #4821).
