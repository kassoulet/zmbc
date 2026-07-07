/**
 * WebGL fragment shaders for the zmbv.tv player.
 */

/** Nearest-neighbor texture sampling — no interpolation, pure pixel edges. */
export const NEAREST_VERTEX = `#version 300 es
in vec2 a_pos;
in vec2 a_tex;
out vec2 v_tex;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_tex = a_tex;
}
`;

export const NEAREST_FRAGMENT = `#version 300 es
precision highp float;
in vec2 v_tex;
out vec4 outColor;
uniform sampler2D u_texture;
void main() {
  outColor = texture(u_texture, v_tex);
}
`;

/** CRT scanline overlay — full-screen pass. */
export const CRT_VERTEX = `#version 300 es
in vec2 a_pos;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
`;

export const CRT_FRAGMENT = `#version 300 es
precision highp float;
out vec4 outColor;
uniform sampler2D u_texture;
uniform vec2 u_resolution;

void main() {
  vec2 uv = gl_FragCoord.xy / u_resolution;
  vec4 color = texture(u_texture, uv);

  // Scanline effect
  float line = sin(gl_FragCoord.y * 1.5) * 0.05;
  color.rgb -= line;

  // Vignette
  float vignette = smoothstep(0.6, 0.3, length(uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.7, vignette);

  outColor = color;
}
`;
