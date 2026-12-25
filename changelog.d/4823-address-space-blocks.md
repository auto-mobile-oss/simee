---
kind: fixed
---
Android: a graphics buffer's block of the goldfish address space is freed when the last process that holds the buffer closes it. `emu` kept every block, so on an API 36 image apps began to abort with `hostMalloc failed` once the 16 GiB area was full, after about 4,600 launches of Settings (#4823).
