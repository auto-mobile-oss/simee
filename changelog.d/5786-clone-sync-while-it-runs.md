---
kind: changed
---
Making an Android device from its image's golden on Linux doesn't wait for the drive (#5786). The device's next start puts it there
while Android boots, and makes it again from the golden if the host lost power or restarted before that.
