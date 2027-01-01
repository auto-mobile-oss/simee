#version 450
// A solid color layer as a shader of its own: the layer's alpha times its color, no texture and no
// branch. Same uniform block as compositor.frag.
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
void main() { outColor = ubo.alpha * ubo.color; }
