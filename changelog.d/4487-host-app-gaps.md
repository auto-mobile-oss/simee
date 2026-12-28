---
kind: fixed
---
`host_app` starts more apps (#4487). An app finds its own content providers by authority and is told who signed it,
the size of `/data` is known, a toast's text is in the output, flags to open a file have Android's numbers in Java
too, and a screen that takes seconds to start is waited for. Native libraries get Android's answers about users,
groups, file attributes, file systems, processors and memory; `epoll`, `eventfd`, `timerfd`, `ALooper`, signals and
semaphores; the app's assets, a Bitmap's pixels and zlib; the memory and mappings `/proc` tells of; relocations in
Android's packed form, and code that asks for a cache line's size; and sockets as on a phone in airplane mode. An app
gets the system image's shared libraries its manifest names, such as `org.apache.http.legacy`. One that ends its own
process says what made it do so, and one whose libraries are all for another processor is refused with that reason.
