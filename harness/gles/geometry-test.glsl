#ifdef VERTEX
#version 310 es
in highp vec4 position;
layout(location = 0) out highp vec4 vs_position;
void main() {
    vs_position = position;
}
#endif
#ifdef FRAGMENT
#version 310 es
precision highp float;
layout(location = 0) in highp vec4 gs_color;
layout(location = 0) out vec4 color;
void main() {
    color = gs_color;
}
#endif
#ifdef HULL
#version 310 es
#ifdef GL_EXT_tessellation_shader
#extension GL_EXT_tessellation_shader : enable
#endif
layout(vertices = 3) out;
layout(location = 0) in highp vec4 vs_position[];
layout(location = 0) out highp vec4 hs_position[];
void main() {
    hs_position[gl_InvocationID] = vs_position[gl_InvocationID];
    gl_TessLevelOuter[0] = 3.0;
    gl_TessLevelOuter[1] = 3.0;
    gl_TessLevelOuter[2] = 3.0;
    gl_TessLevelInner[0] = 3.0;
}
#endif
#ifdef DOMAIN
#version 310 es
#ifdef GL_EXT_tessellation_shader
#extension GL_EXT_tessellation_shader : enable
#endif
layout(triangles, equal_spacing, ccw) in;
layout(location = 0) in highp vec4 hs_position[];
layout(location = 0) out highp vec4 ds_position;
void main() {
    ds_position = hs_position[0] * gl_TessCoord.x + hs_position[1] * gl_TessCoord.y
                + hs_position[2] * gl_TessCoord.z;
}
#endif
#ifdef GEOMETRY
#version 320 es
layout(triangles, invocations = 2) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) in highp vec4 ds_position[];
layout(location = 0) out highp vec4 gs_color;
layout(std140) uniform Values { vec4 blockValue; };
uniform highp vec4 shift[2];
void main() {
    int eye = gl_InvocationID & 1;
    for (int i = 0; i < 3; i++) {
        gs_color = blockValue + vec4(float(eye), 0.0, 0.0, 0.0);
        gl_Layer = eye;
        gl_Position = ds_position[i] + shift[eye];
        EmitVertex();
    }
}
#endif
