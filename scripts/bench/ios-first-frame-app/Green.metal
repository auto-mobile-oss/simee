// What FirstFrame draws: one triangle over the whole layer, green.
#include <metal_stdlib>
using namespace metal;
vertex float4 corner(uint i [[vertex_id]]) { return float4(i == 1 ? 3 : -1, i == 2 ? 3 : -1, 0, 1); }
fragment float4 green() { return float4(0, 1, 0, 1); }
