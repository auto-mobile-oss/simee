#pragma once
#include <stdexcept>
#include <string>
// The second library: with the shared C++ runtime, exceptions and types go between the two.
struct Shape { virtual ~Shape(); virtual int sides() const = 0; };
struct Square : Shape { int sides() const override; };
struct Odd : std::runtime_error { int code; Odd(int c); ~Odd() override; };
extern "C" int part_add(int a, int b);
extern "C" int part_loads;
void part_throw(int kind);
int part_catch(void (*f)());
Shape *part_shape();
