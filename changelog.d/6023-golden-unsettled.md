---
kind: added
---
An iOS settle wait that times out names the busiest process, and the boot's result lists the busiest ones (`busiest`). `golden_ensure` has `on_unsettled: "keep"`, which records a golden that didn't settle with its last load instead of deleting it: `boot_many {clone_from}` warns about it, and the next `golden_ensure` boots it again until it settles.
