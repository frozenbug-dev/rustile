#version 300 es
in vec3 position;
in vec4 color;
uniform mat4 matrix;
out vec4 tint;
out vec2 localPosition;

void main() {
    localPosition = position.xy;
    gl_Position = matrix * vec4(position, 1.);
    tint = vec4(color.rgb * color.a, color.a);
}
