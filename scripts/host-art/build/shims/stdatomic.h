// C++ code that includes <stdatomic.h> (cutils/trace.h does) gets std::atomic names, as bionic
// and C++23 libc++ give it; below C++23 libc++ falls through to the C header, which clashes.
#pragma once
#if defined(__cplusplus)
#include <atomic>
using std::atomic_bool;
using std::atomic_int;
using std::atomic_uint_least64_t;
using std::atomic_load_explicit;
using std::atomic_store_explicit;
using std::atomic_fetch_add_explicit;
using std::atomic_fetch_sub_explicit;
using std::memory_order_relaxed;
using std::memory_order_acquire;
using std::memory_order_release;
using std::memory_order_seq_cst;
#else
#include_next <stdatomic.h>
#endif
