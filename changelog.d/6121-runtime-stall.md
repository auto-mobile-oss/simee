---
kind: fixed
---
A server that accepts a connection and then sends nothing no longer blocks `tooling_stage` for an iOS runtime: a download that stays under 1 KB/s for a minute is tried again from where it stopped, up to three times, and then the next source is used. For stalls and dropped connections alike, the three are counted anew after a try that brought 64 MB or more, so a few breaks in a long download no longer discard it. A stage where `xcodebuild` leaves no image also says why the cache and the catalog weren't used, in `native_skipped` (#6121).
