---
kind: added
---
`host_app` on Linux x86-64 gives an app OpenGL ES and EGL in the sandbox too, once simee's Android renderer is installed: the app's process may read, as files and read-only, the system libraries ANGLE links (`libX11`, `libXext`, `libxcb` and what they need). Nothing else opens (#5841).
