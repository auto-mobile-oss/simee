---
kind: changed
---
The arm64 translator (#6235, opt-in with `EMU_ARM_TRANSLATE=1`): the guest's `IC IVAU` drops one page's translated
blocks instead of the whole code cache, and a block once looked up is found again without walking the guest's page
tables. On hosted arm64 runners a 4 vCPU Android boot on simee's own CPU with translation on now takes about a third of
the interpreted boot's time with guest user code interpreted, and three fifths with it native.
