---
kind: added
---
`host_app` on Linux (#6087): an app's x86-64 library can call more of Android's C library. `swprintf` and `vswprintf` (wide `printf`, with the 128-bit `%Lf`), `vprintf`, and `sscanf`, `fscanf`, `vsscanf` and `vfscanf` as bionic reads them (`%Lf` into Android's `long double`, `%b`, `%m`, `%w8d`, scan sets, widths, a stream put back as bionic's buffer does). `getaddrinfo`, `freeaddrinfo`, `gai_strerror` and `getnameinfo` use Android's `struct addrinfo` and its `EAI_*`, `AI_*` and `NI_*` numbers and look names up with the process's own. `sigsetjmp`, `siglongjmp` and the `setjmp` family keep bionic's 12-word buffer. The wide `scanf` family (`swscanf` and kin) and `sem_clockwait` are still missing.
