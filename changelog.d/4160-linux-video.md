---
kind: fixed
---
`emu` on x86_64 Linux plays video on Android 16 (API 36): the image's software decoder aborted on the first frame (`Assertion failed: !rcEnc->hasYUVCache()`), because the renderer wasn't given the features the image lists (`YUVCache`), as it is on macOS. And an image that draws with the host's GL (API 29 to 33, and API 34 phone, TV and Automotive images), which can't boot there, is refused with the reason instead of never finishing its boot.
