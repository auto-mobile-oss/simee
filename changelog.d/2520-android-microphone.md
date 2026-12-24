---
kind: added
---
`mic_source` works on Android (#2520): apps on a device simee's emu runs hear a tone, a WAV file or
silence in place of the microphone, fed through emu's sound card with no host audio device. The reply
says whether an app is recording it and how much it has heard. On both platforms `mic_source` also
takes `loop`, `delay_ms` and `duration_ms`, a file's `gain` goes up to 10, and a call with no
`source` reads what is set.
