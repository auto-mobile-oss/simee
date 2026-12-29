---
kind: changed
---
Apps on host ART on a Mac start sooner (#5729): the table of the system's fonts is made once, with the boot image, and each start reads it. As on a phone, `SystemFonts.getAvailableFonts()` now lists the fonts, and a font asked for as `arial` or `georgia` keeps that family name.
