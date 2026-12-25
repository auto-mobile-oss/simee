---
kind: performance
---
Android prototype validation (#4717): the path of a key is built without a regular expression match, which on Android allocated a native matcher for every key of the document.
