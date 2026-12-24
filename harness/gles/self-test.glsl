#ifdef VERTEX
#version 310 es
#extension GL_OVR_multiview2 : require
layout(num_views = 2) in;
in vec4 position;
flat out highp uint eye;
void main() {
    gl_Position = position;
    eye = gl_ViewID_OVR;
}
#endif
#ifdef FRAGMENT
#version 310 es
precision highp float;
flat in highp uint eye;
layout(std140, binding = 6) uniform Values { vec4 blockValue; };
layout(std430, binding = 3) readonly buffer Storage { float stored; };
uniform highp sampler2D sampleColor;
uniform float offsets[2];
uniform ivec2 signedValues;
uniform uint unsignedValue;
uniform highp sampler2DShadow sampleDepth;
layout(location = 0) out vec4 color;
void main() {
    float sampled = texelFetch(sampleColor, ivec2(0), 0).r;
    float shadow = texture(sampleDepth, vec3(0.5, 0.5, 0.25))
                 - texture(sampleDepth, vec3(0.5, 0.5, 0.75));
    color = vec4(float(eye) + blockValue.x + offsets[0] - offsets[1],
                 stored + float(signedValues.x + signedValues.y),
                 sampled + float(unsignedValue) - 2.0, shadow);
}
#endif
