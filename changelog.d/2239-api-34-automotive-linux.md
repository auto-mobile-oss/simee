---
kind: added
---
`emu` boots API 34 Automotive images on x86-64 Linux (#2239), with and without the Play Store. It
refused them before, because they draw with the host's GL and there is none on Linux. They now draw
through the image's own ANGLE, and videos play. API 34 phone and Wear OS images are still refused, and the
message says what doesn't work on them yet.
