---
kind: added
---
`host_app` on a Mac: an app can use what is drawn into a `SurfaceTexture` as a texture in its own OpenGL (`updateTexImage`,
`attachToGLContext`, `detachFromGLContext`, `getTransformMatrix`, `getTimestamp`), with the answers an Android 16 emulator gives (#5841).
`EGL14.eglInitialize` works without the arrays for its version, as on a phone.
