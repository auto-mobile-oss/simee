---
kind: added
---
`host_app` (experimental) on x86-64 Linux loads an app's own `lib/x86_64` libraries: `System.loadLibrary`, the libraries they need,
`JNI_OnLoad`, natives by registration or by name, `dlopen`, `dlsym`, `dladdr`, `dl_iterate_phdr`, thread-local variables and C++
exceptions work, inside the sandbox. A function simee has no answer for still ends the run and names it (#5573).
