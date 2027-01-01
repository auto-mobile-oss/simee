#version 450
// The same plane-alpha device layer as alpha_texture.frag with its alpha in push constants (8 floats
// as quadbench --push gives them; the last is the alpha) instead of the 68-float uniform block. Its
// picture is not the texture's: the alpha is not 1. Only the time is compared.
layout(binding = 0) uniform sampler2D texSampler;
layout(push_constant) uniform Push { vec4 unused; vec4 alpha; } p;
layout(location = 0) in vec2 fragTexCoord;
layout(location = 0) out vec4 outColor;
void main() { outColor = p.alpha.wwww * texture(texSampler, fragTexCoord); }
