---
kind: fixed
---
A power cut right after `emu` made an image's settled user data (its golden) could leave it damaged without `emu` noticing, and
every device made from it later with it (#3273). It is now on the drive before `emu` uses it.
