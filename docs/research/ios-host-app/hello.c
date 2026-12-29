// Step 1: a plain simulator binary. Prints the bootstrap port it was given and what dyld loaded.
#include <mach/mach.h>
#include <mach-o/dyld.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/utsname.h>
int main(void) {
  mach_port_t bp = 0;
  task_get_bootstrap_port(mach_task_self(), &bp);
  printf("hello pid-less: bootstrap=0x%x images=%u\n", bp, _dyld_image_count());
  for (uint32_t i = 0; i < _dyld_image_count() && i < 4; i++) printf("  %s\n", _dyld_get_image_name(i));
  return 0;
}
