#version 450
#extension GL_EXT_shader_explicit_arithmetic_types : warn
layout(location = 0) out vec4 out_color;
void main() { uint64_t a = 3u; uint64_t b = a + 1u; out_color = vec4(float(b)); }
