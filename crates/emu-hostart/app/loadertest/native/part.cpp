#include "part.h"
Shape::~Shape() = default;
int Square::sides() const { return 4; }
Odd::Odd(int c) : std::runtime_error("odd " + std::to_string(c)), code(c) {}
Odd::~Odd() = default;
int part_loads;
__attribute__((constructor)) static void started() { part_loads++; }
int part_add(int a, int b) { return a + b; }
void part_throw(int kind) {
  if (kind == 0) throw Odd(7);
  if (kind == 1) throw std::out_of_range("range");
  throw kind;
}
int part_catch(void (*f)()) {
  try { f(); } catch (const Odd &o) { return o.code; } catch (const std::logic_error &) { return -1; } catch (int i) { return i; }
  return 0;
}
Shape *part_shape() { return new Square; }
