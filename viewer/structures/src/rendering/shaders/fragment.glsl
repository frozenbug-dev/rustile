#version 300 es
precision highp float;
in vec4 tint;
uniform mat3 toGround;
uniform vec2 viewport;
uniform int sections;
uniform vec4 cuts[MAX_SECTIONS];
uniform float halfWidth;
out vec4 result;

// Each section stores a centre and lateral unit vector in local metres.
// Test the opening at ground level so the street hides the rest of the bore.
bool insideOpening(vec2 p) {
    for (int i = 1; i < sections; i++) {
        vec4 a = cuts[i - 1], b = cuts[i];
        float u = dot(p - a.xy, vec2(-a.w, a.z));
        float v = dot(p - b.xy, vec2(-b.w, b.z));
        if (u < -.26 || v > .02) continue;
        float t = clamp(u / max(.001, u - v), 0., 1.);
        vec4 c = mix(a, b, t);
        if (abs(dot(p - c.xy, c.zw)) <= halfWidth + .15) return true;
    }
    return false;
}

void main() {
    if (sections > 0) {
        vec3 g = toGround * vec3(gl_FragCoord.xy / viewport * 2. - 1., 1.);
        if (!insideOpening(g.xy / g.z)) discard;
    }
    result = tint;
}
