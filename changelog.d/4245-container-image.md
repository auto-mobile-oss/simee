---
kind: added
---
A container image definition for Android devices on x86_64 Linux hosts with KVM (#4245): `packaging/oci` builds an
image of `simee`, `emu` and the renderer's libraries from a release archive. It runs as a user that isn't root, with
`--device /dev/kvm` and no `--privileged`, serves the API or MCP, and downloads platform-tools, the system image and
the renderer into a volume on the first start, once `SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1` accepts Google's license. No
image is published yet: `docs/install.md` says how to build and run it.
