---
kind: added
---
Release archives for Apple silicon carry `ios-helpers/`: the network shaper, the accessibility helper, the audio helper and the other programs and libraries simee uses in a simulator, already built (#3666). The first call that needs one no longer compiles it, and no simulator SDK has to be installed for it. A simee built from source still builds them on first use, and `doctor` says which it is.
