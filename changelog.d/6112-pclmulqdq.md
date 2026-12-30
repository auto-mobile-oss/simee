---
kind: fixed
---
Without KVM, API 29 x86_64 images no longer hang (#6112): simee's own CPU now offers PCLMULQDQ beside AES,
which that image's kernel uses. They boot to the home screen now that 32-bit code is translated too (#6113).
