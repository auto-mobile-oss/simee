---
kind: changed
---
The arm64 translator (#6235, opt-in with `EMU_ARM_TRANSLATE=1`) runs floating point, Advanced SIMD and the
cryptographic instructions (AES, SHA, PMULL and the rest the host's CPU has) as translated code, with their loads
and stores and `FPCR` and `FPSR`, instead of leaving each one to the interpreter.
