---
kind: added
---
A native library on host ART can play through OpenSL ES (an engine, an output mix and an audio player with an Android simple buffer queue, at a speaker's pace, though nobody hears it) and call `wcstombs`, `regcomp`, `regexec`, `regerror`, `regfree`, `tmpnam`, `creat`, `gethostbyname_r`, `iswgraph` and `pthread_attr_setguardsize` as Android's C library answers them (#5702).
