---
kind: changed
---
The on-device Android build compiles Kotlin lambdas as kotlinc does by default (`invokedynamic`), not as a class each, which is rules_kotlin's default (#4731).
