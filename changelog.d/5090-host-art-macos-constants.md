---
kind: fixed
---
A host ART built by `scripts/host-art/build` on macOS opens sockets and creates files through channels (#5090): libcore passed Linux's numbers for `AF_INET6`, `O_CREAT` and the errno values to macOS's C library.
