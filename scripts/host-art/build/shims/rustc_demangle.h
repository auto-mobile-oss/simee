// simee host ART build: libunwindstack demangles Rust symbols with a Rust library this build
// doesn't compile. Rust frames print mangled.
#pragma once
#include <stddef.h>
static inline char* rustc_demangle(const char*, char*, size_t*, int*) { return NULL; }
