#version 450
// A plane-alpha device layer as gfxstream's compositor would draw it with a shader of its own: the
// texture times the layer's alpha, no branch on the layer's kind (compositor.frag has one, and its
// color transform, which keep llvmpipe off its scanline path). Same uniform block as compositor.frag.
layout(binding = 0) uniform sampler2D texSampler;
layout(binding = 1) uniform UniformBufferObject {
    mat4 posTransform;
    mat4 texcoordTransform;
    mat4 colorTransform;
    uvec4 mode;
    vec4 alpha;
    vec4 color;
} ubo;
layout(location = 0) in vec2 fragTexCoord;
layout(location = 0) out vec4 outColor;
void main() { outColor = ubo.alpha * texture(texSampler, fragTexCoord); }
