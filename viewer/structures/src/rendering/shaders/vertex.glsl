#version 300 es
in vec3 position;
in vec4 color;
uniform mat4 matrix;
out vec4 tint;

void main() {
    gl_Position = matrix * vec4(position, 1.);
    tint = vec4(color.rgb * color.a, color.a);
}
