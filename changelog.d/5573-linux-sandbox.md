---
kind: added
---
`host_app` runs an app confined on Linux x86-64 (#5573): Landlock for files and a seccomp filter for system calls, so the app writes only in its run's folder, reads only that, the runtime and its APK, has no network of any kind, can't start another program or signal, trace or read another process, and gets none of your environment. It is tried before each run, and a kernel without Landlock version 3 (Linux 6.2) is refused with the kernel feature it lacks and `--no-sandbox`, never half confined. `--no-sandbox` is no longer needed on a kernel that has it.
