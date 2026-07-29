/**
 * WebGL fragment shaders for the zmbc.stream player.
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

/** CRT full-screen pass vertex shader (shared by all presets).
 *  Flips Y in the UV mapping to match the texcoord convention used by
 *  the main render pass (bottom-of-screen → top-of-texture), compensating
 *  for WebGL's bottom-to-top pixel upload order. Without this flip the
 *  CRT pass renders the video frame inverted. */
export const CRT_VERTEX = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  gl_Position = vec4(a_pos, 0.0, 1.0);
  v_uv = a_pos * vec2(0.5, -0.5) + 0.5;
}
`;

// ── CRT preset: Scanlines + vignette (original) ──────────────────────

export const CRT_SCANLINE = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);

  // Scanline effect
  float line = sin(gl_FragCoord.y * 1.5) * 0.05;
  color.rgb -= line;

  // Vignette
  float vignette = smoothstep(0.6, 0.3, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.7, vignette);

  outColor = color;
}
`;

// ── CRT preset: Shadow mask (RGB phosphor triad grid) ────────────────

export const CRT_SHADOW_MASK = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);
  vec2 pos = gl_FragCoord.xy;

  // Shadow mask: every 3rd pixel is a different phosphor color
  // Triad pattern repeats every 3 pixels horizontally, 1 pixel vertically
  float mask = 1.0;
  int x = int(mod(pos.x, 3.0));
  int y = int(mod(pos.y, 2.0));

  // Offset the mask pattern every other row for a delta-nabla layout
  int offset = y;
  int slot = (x + offset) % 3;

  // Darker gaps between phosphor dots
  float gap = 0.6;
  if (slot == 0) { color.r *= 1.2; color.g *= 0.5; color.b *= 0.5; }
  if (slot == 1) { color.r *= 0.5; color.g *= 1.2; color.b *= 0.5; }
  if (slot == 2) { color.r *= 0.5; color.g *= 0.5; color.b *= 1.2; }

  // Scanlines
  float scanline = sin(pos.y * 1.2) * 0.08;
  color.rgb -= scanline;

  // Vignette
  float vignette = smoothstep(0.65, 0.25, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.6, vignette);

  outColor = color;
}
`;

// ── CRT preset: Aperture grille (Sony Trinitron vertical stripes) ────

export const CRT_APERTURE_GRILLE = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);
  vec2 pos = gl_FragCoord.xy;

  // Vertical RGB phosphor stripes (aperture grille)
  int stripe = int(mod(pos.x, 3.0));

  // Thin dark lines between stripes: compute distance to nearest stripe center
  float edge = min(min(abs(mod(pos.x, 3.0) - 0.5),
                       abs(mod(pos.x, 3.0) - 1.5)),
                       abs(mod(pos.x, 3.0) - 2.5));
  float grilleMask = smoothstep(0.0, 0.15, edge);

  if (stripe == 0) color.rgb *= vec3(1.15, 0.55, 0.55);
  if (stripe == 1) color.rgb *= vec3(0.55, 1.15, 0.55);
  if (stripe == 2) color.rgb *= vec3(0.55, 0.55, 1.15);

  color.rgb *= 0.65 + 0.35 * grilleMask;

  // Scanlines
  float scanline = sin(pos.y * 1.3) * 0.06;
  color.rgb -= scanline;

  // Vignette
  float vignette = smoothstep(0.65, 0.25, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.6, vignette);

  outColor = color;
}
`;

// ── CRT preset: Phosphor RGB (glowing phosphor dots) ─────────────────

export const CRT_PHOSPHOR_RGB = `#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 outColor;
uniform sampler2D u_texture;

void main() {
  vec4 color = texture(u_texture, v_uv);
  vec2 pos = gl_FragCoord.xy;

  // Phosphor dot pattern: each pixel is a colored dot with a dark surround
  vec2 cell = floor(pos / 2.0);
  int cx = int(mod(cell.x, 3.0));
  int cy = int(mod(cell.y, 2.0));

  // Dot position within 2x2 cell
  vec2 sub = mod(pos, 2.0) - 0.5;
  float dot = smoothstep(0.95, 0.75, length(sub));

  // RGB phosphor colors
  vec3 phosphor;
  if (cy == 0) {
    if (cx == 0) phosphor = vec3(1.3, 0.4, 0.4);
    if (cx == 1) phosphor = vec3(0.4, 1.3, 0.4);
    if (cx == 2) phosphor = vec3(0.4, 0.4, 1.3);
  } else {
    // Offset pattern for second row
    if (cx == 0) phosphor = vec3(0.4, 0.4, 1.3);
    if (cx == 1) phosphor = vec3(1.3, 0.4, 0.4);
    if (cx == 2) phosphor = vec3(0.4, 1.3, 0.4);
  }

  color.rgb *= mix(vec3(0.55), phosphor, dot * 0.5);

  // Scanlines
  float scanline = sin(pos.y * 1.4) * 0.06;
  color.rgb -= scanline;

  // Vignette
  float vignette = smoothstep(0.65, 0.25, length(v_uv - 0.5));
  color.rgb = mix(color.rgb, color.rgb * 0.55, vignette);

  outColor = color;
}
`;

/** Available CRT presets. */
export const CRT_PRESETS = ["off", "scanline", "shadow-mask", "aperture-grille", "phosphor-rgb"] as const;
export type CRTPreset = (typeof CRT_PRESETS)[number];

/** Map preset name to fragment shader source. */
export function crtFragmentShader(preset: CRTPreset): string | null {
  switch (preset) {
    case "scanline":        return CRT_SCANLINE;
    case "shadow-mask":     return CRT_SHADOW_MASK;
    case "aperture-grille": return CRT_APERTURE_GRILLE;
    case "phosphor-rgb":    return CRT_PHOSPHOR_RGB;
    default:                return null;
  }
}
