---
kind: added
---
`emu` on x86_64 Linux boots Google's API 29 to 33 images, phones and cars, and the API 34 to 36 images it refused there because they draw with the host's GL.
They draw through simee's own renderer, so run `emu -provision-renderer` once (#6013). API 29 and 30 need KVM: without it, API 29 doesn't boot and API 30 takes 12 minutes.
