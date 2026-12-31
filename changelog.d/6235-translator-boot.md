---
kind: changed
---
The arm64 translator (#6235, opt-in with `EMU_ARM_TRANSLATE=1`): the guest's `IC IVAU` drops one page's translated
blocks instead of the whole code cache, and a block once looked up is found again without walking the guest's page
tables, so an Android boot on simee's own CPU takes about half as long as before with translation on.
