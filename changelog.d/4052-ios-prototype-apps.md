---
kind: added
---
`simee prototype-stamp --platform ios` makes an iOS simulator app of a prototype spec, with its own id, name, icon and permission reasons. `prototype_launch` starts it, and it can post and schedule notifications, which a prototype shown inside another app can't. The template is AutoMobile's viewer app, which `scripts/ondevice-build.sh ios:prototype-viewer` builds.
