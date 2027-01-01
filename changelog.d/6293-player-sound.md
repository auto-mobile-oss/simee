---
kind: added
---
The web player plays a recording's sound in time with the picture: Opus from the WebM, or the PCM of one that isn't transcoded yet, also while it is still being recorded. Volume and mute work, and it is silent at speeds other than 1x. Sound that is missing, damaged or refused by the browser never stops the picture, and `state.sound` says why. (#6293)
