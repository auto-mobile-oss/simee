//! What decides between the interpreter and the code generator of simee's own CPU translator (#4827,
//! docs/design/x86-translator.md section 7): a real CPU. It will make a state and up to 8 instructions,
//! run them in the interpreter, in generated code and on the CPU through `emu-kvm`, compare registers,
//! memory, faults and the flags the manual defines, and shrink what differs.
//!
//! Not built yet: piece 3 of the design's section 9 writes all of it, and the design gives it no
//! signatures, since nothing depends on it.
