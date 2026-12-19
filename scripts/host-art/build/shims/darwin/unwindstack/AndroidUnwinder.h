// The part of libunwindstack's AndroidUnwinder.h that ART's runtime names on macOS, where
// libunwindstack (ELF and ptrace based) is not built. ART's native_stack_dump.cc has an
// __APPLE__ branch that dumps no native frames; thread.cc and thread_list.cc only construct an
// unwinder and pass it to it.
#pragma once

#include <string>
#include <vector>

namespace unwindstack {

class AndroidLocalUnwinder {
 public:
  AndroidLocalUnwinder() = default;
  AndroidLocalUnwinder(const std::vector<std::string>&, const std::vector<std::string>&) {}
  void set_check_global_elf_cache(bool) {}
};

}  // namespace unwindstack
