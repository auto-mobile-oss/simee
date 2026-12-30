---
kind: fixed
---
API 29 x86_64 images boot without KVM (#6112): simee's own CPU now offers PCLMULQDQ beside AES,
which that image's kernel uses for AES-GCM whenever there is AES.
