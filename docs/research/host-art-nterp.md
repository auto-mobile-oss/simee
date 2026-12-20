# Host ART: nterp under the heap window

[#4575](https://github.com/auto-mobile-oss/simee/issues/4575), part of
[#4514](https://github.com/auto-mobile-oss/simee/issues/4514), stage 2 of
[host-art.md](host-art.md) section 10. The owner's goal (2026-12-20) is fast local app development
on macOS: nterp, ART's assembly interpreter, is what makes host ART start and run an app's dex
several times faster than the switch interpreter, and the macOS arm64 build had to leave it off
because of the heap window. This page is the design, the list of every place the assembly changed
(so a reviewer can check none is missing), what was run and what was only assembled, and the
numbers. Tags as in host-art.md: **[verified]** run here with the command given, **[assembled]**
assembled but not run, **[inferred]** reasoned.

## The problem

ART keeps a heap reference as 32 bits. macOS arm64 reserves the low 4 GB (`__PAGEZERO`), so the
heap lives in a 4 GB-aligned 4 GB window (`libartbase/base/casts.h`: `HeapWindowBase()`,
`reinterpret_cast32`), and a reference is the offset into it: the address is the window's base
plus the offset, and null is 0. The runtime's C++ was made to convert (patches
`art.heap-window.patch`, `art.heap-window.readbarrier.patch`). nterp's assembly reads a reference
into a register and uses the register as an address, so under the flag `IsNterpSupported()` was
false and `parsed_options.cc` forced `-Xint`.

## The convention (both architectures)

- In dex registers (the vregs and the references array), fields, array elements, `GcRoot`s and
  the quick ABI's argument registers a reference is the 32-bit offset. A 32-bit load
  (`movl`, `ldr w`) zero-extends, so the 64-bit register holds the offset.
- An offset becomes an address only to be dereferenced (`HEAP_ADD`), to be marked by a read
  barrier, to mark a card (the card is the address >> 7, not the low 32 bits of it) or to be passed
  to a runtime function that takes a pointer (`HEAP_ADD_OR_NULL`: null stays 0). The base is read
  from the `Thread` (`THREAD_HEAP_WINDOW_BASE_OFFSET`, a field added at the end of `tlsPtr_` with
  the flag, so no other offset moves), one load from the thread register (`%gs`, `x19`) and one
  add.
- A store of a reference truncates (`movl`, `str w`), which turns an address back into the offset.
  Values nterp gets from its thread cache (classes, strings, fields, methods) and the pointers the
  runtime returns are addresses already; truncating one on store gives the offset.
- Null checks stay on the 32-bit value, before the base is added.
- The quick entrypoints nterp calls (`art_quick_aput_obj`, `art_quick_lock_object`,
  `art_quick_check_instance_of`, the read barrier mark functions, the allocation entrypoints,
  `art_quick_deliver_exception`, `art_quick_handle_fill_data`) take addresses and, for the mark
  functions, return one. The trampolines that take a raw receiver (resolution, imt conflict,
  proxy invoke handler, invoke-polymorphic) convert it, and the invoke stubs normalize an
  `Object*` result (nterp returns the offset, the runtime's own code an address).
- Implicit null checks: `invoke-virtual` and `invoke-interface` load the receiver's class with no
  check; a null receiver is the window's base, and the load faults at the base plus the class
  offset (0). `NullPointerHandler::IsValidFaultAddress` and `artThrowNullPointerExceptionFromSignal`
  subtract the base, so a fault in the window's first page is a null pointer. The window's first
  pages are never mapped (`MemMap` hands out nothing below `LOW_MEM_START`), and they stay
  unmapped on purpose: macOS reports a fault on a `PROT_NONE` page as `SIGBUS` and on an unmapped
  address as `SIGSEGV`, and the handler is the `SIGSEGV` one.
- Without the flag every new macro is empty and every changed operand is the original text
  (`HREG(r32, r64)` is the 32-bit name): `smoke/asm-unchanged.sh` shows nterp's and the quick
  entrypoints' `.text` and unwind tables byte-identical with and without the patch, for x86_64 and
  arm64 **[verified]**.

## Every place

Macros: `asm_support_x86_64.S` and `asm_support_arm64.S` (`HEAP_ADD`, `HEAP_ADD_OR_NULL`,
`HEAP_BASE`, `HREG` on x86_64; the arm64 ones take the scratch register: `ip`/`ip2` in nterp,
`xIP0` in the stubs; never `x18`).

x86_64, `runtime/interpreter/mterp/x86_64ng/`:

- `main.S`: `OP_SGET`, `OP_SPUT` (both copies: the fast path and the volatile one): the declaring
  class of the field gets the base before the read barrier check and the access.
  `OP_IPUT_INTERNAL`, `OP_IGET`: the object gets the base after the null check.
  `fetch_field_from_fast_path`: the declaring class goes to `NterpGetLocal*Field` as an address.
  `ExecuteNterpWithClinitImpl`: the declaring class (status, clinit thread id).
  `common_errArrayIndex`: reads the array's length through the address.
  `NterpPutObjectInstanceField` (two copies): the object, so the card is marked from its address.
  `NterpGetObjectInstanceField`: the object (gray bit, field load), and the loaded value before
  `art_quick_read_barrier_mark_reg00`. `NterpPutObjectStaticField` (two copies) and
  `NterpGetObjectStaticField`: the class, and the card from its address; the loaded value before
  the mark. `NterpHandleInvokeInterfaceOnObjectMethod[Range]`: the class for the vtable index.
- `array.S`: `aget*`, `aput*`, `aput-object`, `array-length`: the array after the null check, the
  element loaded by `aget-object` before the mark call, the value for `art_quick_aput_obj`;
  `fill-array-data`: the array for `art_quick_handle_fill_data`.
- `object.S`: `check-cast`, `instance-of` (fast path and slow path, the super class walk, the
  array component type checks, and the dead copy of them in `check-cast`'s slow path): the object
  for `art_quick_check_instance_of` / `artInstanceOfFromCode`, every class loaded from memory
  before its next dereference.
- `invoke.S`: `invoke-virtual`, `invoke-interface`: the class load goes through `[receiver +
  base]`, so a null receiver faults at the base, then the class gets the base for the vtable /
  imt. `invoke-direct`, `invoke-super`, `invoke-polymorphic`: the null check by a load, the same.
- `control_flow.S`: `throw`: the exception for `art_quick_deliver_exception`.
- `other.S`: `monitor-enter`, `monitor-exit`: the object for `art_quick_lock_object` /
  `art_quick_unlock_object`. `move-exception`: clears the whole 64-bit `Thread::exception`
  (`movl $0` left the window's base in the upper half).

x86_64, `runtime/arch/x86_64/quick_entrypoints_x86_64.S`: `READ_BARRIER_MARK_REG` (the forwarding
address in a lock word is an offset), `art_quick_aput_obj` (classes loaded from memory, the card
marked from the 64-bit address, `artIsAssignableFromCode`'s arguments),
`COMPUTE_ARRAY_SIZE_UNKNOWN` (the component type), `art_quick_resolution_trampoline`,
`INVOKE_TRAMPOLINE_BODY` (the imt conflict trampoline), `art_quick_proxy_invoke_handler`,
`art_quick_invoke_polymorphic` and `..._with_hidden_receiver` (the receiver), and
`art_quick_invoke_stub` / `art_quick_invoke_static_stub` (an `Object*` result).

arm64, `runtime/interpreter/mterp/arm64ng/`:

- `main.S`: `WRITE_BARRIER_IF_OBJECT` takes the holder's 64-bit address;
  `ExecuteNterpWithClinitImpl`: the declaring class.
- `array.S`: `aget*`, `aput*`, `array-length`, `fill-array-data`, as for x86_64.
- `object.S`: `check-cast`, `instance-of` (fast and slow paths), `iget*` and `iput*` (fast and
  slow paths, the read barrier label), `sget*` and `sput*` (fast and slow paths, the class and the
  loaded value before the marks).
- `invoke.S`: `invoke-virtual`, `invoke-interface`: the class load through `[receiver, base]`.
- `control_flow.S` (`throw`) and `other.S` (`monitor-enter`, `monitor-exit`), as for x86_64.

arm64, `runtime/arch/arm64/quick_entrypoints_arm64.S`: `INVOKE_TRAMPOLINE_BODY`,
`art_quick_resolution_trampoline`, `art_quick_proxy_invoke_handler`,
`art_quick_invoke_polymorphic` and `..._with_hidden_receiver`, both invoke stubs
(`INVOKE_STUB_CALL_AND_RETURN`), `art_quick_aput_obj` (non-marking and marking paths, and the Baker
helper macros), `READ_BARRIER_MARK_REG` (the 64-bit register in and out, the forwarding address),
`COMPUTE_ARRAY_SIZE_UNKNOWN`.

Runtime C++: `thread.h` and `thread.def` (the base in the `Thread`), `fault_handler.h` and
`quick_throw_entrypoints.cc` (the null page is the window's first), `nterp.cc` (`filled-new-array`
reads its registers as offsets), `parsed_options.cc` (the JIT off instead of `-Xint`),
`mem_map.cc` (see above), and two defects in the existing window support that the smoke found,
both in the switch interpreter too: `InterpreterJni`'s `ObjArg` read a reference argument of a
native method as an address (`reinterpret_cast32`), and `CopyArgumentsFromCallerFrame` (the
invoke-polymorphic path) compared a vreg's offset with an address, so a reference argument of
`MethodHandle.invokeExact` arrived null.

## Checked and left alone

- `art_quick_lock_object`, `art_quick_unlock_object`, `art_quick_check_instance_of`,
  `art_quick_handle_fill_data`, `art_quick_deliver_exception`: they use the full register as an
  address, and nterp now passes addresses.
- The allocation entrypoints' fast paths (`new-instance`, `new-array`): the class comes from the
  thread cache as an address, and `movl %edi, ...(%rax)` stores its offset in the header.
- `ExecuteNterpImpl`'s argument setup, nterp-to-nterp calls, the shorty loops, string init
  (`UPDATE_REGISTERS_FOR_STRING_INIT` compares and stores 32 bits): offsets throughout.
- `const-string`, `const-class`, `return-object`, `move-object*`, `move-result-object`: an
  address from the cache or the runtime, truncated by the store.
- `art_quick_generic_jni_trampoline`, `art_quick_to_interpreter_bridge`: reference arguments are
  read from the frame as `StackReference`s, which the window's C++ already converts.
- `art_quick_osr_stub`, the introspection thunks: for compiled code and the JIT (#4576).

## What was run

[to be filled with the commands and results]

## Measurements

[to be filled]

## Not done

- The JIT and compiled code (#4576): nterp is the only code that knows the base.
- A Mac run: the macOS arm64 build was not available in this pass.
