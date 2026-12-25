---
kind: fixed
---
A host ART built by `scripts/host-art/build` knows its time zones (#4578): `TimeZone.getTimeZone("America/New_York")` was GMT and `ZoneId.of` threw. On macOS it also holds one copy of ICU instead of two.
