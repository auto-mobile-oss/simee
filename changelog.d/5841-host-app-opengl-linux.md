---
kind: added
---
`host_app` (experimental) on x86-64 Linux gives an app OpenGL ES 3.1 and EGL, as on an Apple silicon Mac, when simee's Android
renderer is installed (`emu -provision-renderer`): an app's own library, Java's `GLES10` to `GLES32`, `EGL14` and `GLSurfaceView`, and a
`SurfaceTexture`'s pictures in the app's own OpenGL. ANGLE draws on the CPU with SwiftShader through its headless display, with no
`DISPLAY` and no GPU. Without the renderer nothing changes: the phone says it has no OpenGL. In the sandbox it doesn't work yet, because
ANGLE links the system's X11 libraries, which the sandbox doesn't let the app read; the sandbox is unchanged (#5841).
