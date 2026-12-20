/* <elf.h> for hosts whose glibc is older than the names libunwindstack uses: ELFCOMPRESS_ZSTD
 * (glibc 2.36) and NT_RISCV_VECTOR (2.38), as on Ubuntu 22.04's 2.35. Values from the ELF gABI
 * and Linux. */
#include_next <elf.h>

#ifndef ELFCOMPRESS_ZSTD
#define ELFCOMPRESS_ZSTD 2
#endif
#ifndef NT_RISCV_VECTOR
#define NT_RISCV_VECTOR 0x901
#endif
