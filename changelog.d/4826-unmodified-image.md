---
kind: added
---
`emu -unmodified-image`, or `simee.image=unmodified` in an AVD's `config.ini`, boots the Android image exactly as shipped. By default emu
changes a few things of it in memory, to boot faster or to keep known faults away; this turns all of them off at once
(docs/android.md, "What emu changes in the Android image", which also says what it costs).
