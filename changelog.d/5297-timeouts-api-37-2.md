---
kind: fixed
---
API 37.2: on an emulated CPU Android's timeouts are 10 times as long, as on the other images from API 31 on, and `EMU_TIMEOUT_MULTIPLIER`
holds on every CPU (#5297). Before, they were 3 times as long, whatever was asked for: these images set `ro.hw_timeout_multiplier=3` in
`/vendor/build.prop`, which `init` reads last. emu now turns such a line off in memory, in any partition; the image's files stay as they
are, and `-unmodified-image` keeps the image's own number.
