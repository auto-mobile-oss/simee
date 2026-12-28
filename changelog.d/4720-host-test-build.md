---
kind: fixed
---
`host_test` with `framework: true` (#4720): the runner sets the image's build properties while layoutlib's library loads, which is when it derives `ro.product.cpu.abilist`, so `android.os.Build` has its ABI lists on host ART. On host ART, `localhost` is 127.0.0.1 alone, as on a device, and Conscrypt no longer tries its desktop JVM library, which ended the runtime.
