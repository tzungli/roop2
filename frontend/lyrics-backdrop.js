// ============================================================================
// rooPlayer — Dynamic lyrics backdrops
//
// Each song gets one randomly chosen scene, made from its album cover. The scene stays for the
// whole song and cross-fades slowly to the next one. "drift" stands for the picture itself, moved
// by app.js, with this canvas transparent: it is used only where WebGL is not available.
//
// The motion does not follow the system's reduced-motion setting: the player has its own button.
//
// Every scene goes through finish(), which limits the relative luminance, so the lyrics keep their
// contrast with any cover. The picture is small (at most 1280 px wide) and drawn 30 times a second.
// ============================================================================
(function () {
  'use strict';

  const FRAME_MS = 1000 / 30;
  const FADE_SONG_S = 6;
  const FADE_OPEN_S = 1.4;
  const OFF_MS = 1100;
  const COVER_WAIT_MS = 4000;
  const ON_SCREEN_CHECK_MS = 2000;
  const MAX_WIDTH = 1280;

  const VERTEX = `#version 300 es
in vec2 a; void main() { gl_Position = vec4(a, 0., 1.); }`;

  const COMMON = `#version 300 es
precision highp float;
out vec4 outColor;
uniform vec2 R;      // canvas size
uniform float T;     // scene time in seconds
uniform vec4 S;      // random numbers of this song, 0..1
uniform vec3 C0, C1, C2, C3; // cover colours: main, second, third, light
uniform vec2 B;      // left and right edge of the lyrics, 0..1
uniform sampler2D K; // cover, with smaller copies for blurring
uniform float E;     // exposure: 1 / brightness of the light parts of the cover

float h1(vec2 p) { vec3 q = fract(vec3(p.xyx) * .1031); q += dot(q, q.yzx + 33.33); return fract((q.x + q.y) * q.z); }
vec2 h2(vec2 p) { vec3 q = fract(vec3(p.xyx) * vec3(.1031, .1030, .0973)); q += dot(q, q.yzx + 33.33); return fract((q.xx + q.yz) * q.zy); }
float noise(vec2 p) {
  vec2 i = floor(p), f = fract(p);
  f = f * f * f * (f * (f * 6. - 15.) + 10.);
  return mix(mix(h1(i), h1(i + vec2(1, 0)), f.x), mix(h1(i + vec2(0, 1)), h1(i + vec2(1, 1)), f.x), f.y);
}
float fbm(vec2 p) {
  float v = 0., a = .5;
  for (int i = 0; i < 4; i++) { v += a * noise(p); p = mat2(1.6, 1.2, -1.2, 1.6) * p + 7.3; a *= .5; }
  return v / .9375;
}
mat2 rot(float a) { float c = cos(a), s = sin(a); return mat2(c, -s, s, c); }
// Cover at a blur level: 0 is sharp, each step doubles the blur
vec3 pic(vec2 uv, float blur) {
  uv = 1. - abs(1. - mod(uv, 2.));
  float r = .7 * exp2(blur) / 512.;
  return (textureLod(K, uv, blur).rgb * 2. + textureLod(K, uv + vec2(r, r * .5), blur).rgb + textureLod(K, uv - vec2(r, r * .5), blur).rgb
    + textureLod(K, uv + vec2(-r * .5, r), blur).rgb + textureLod(K, uv + vec2(r * .5, -r), blur).rgb) / 6.;
}
// Where a point of the screen lies on the cover, which fills the screen; the camera slowly pans and zooms
vec2 frame(vec2 p) {
  float w = max(R.x / R.y, 1.), part = (.8 + .1 * sin(T * .09 + S.z * 6.)) / w;
  vec2 drift = vec2(sin(T * .075 + S.x * 6.), cos(T * .06 + S.y * 6.)) * .055;
  return vec2(.5, 1. - mix(part * .5, 1. - part * .5, .3)) + p * part + drift;
}
vec3 finish(vec3 c) {
  c = max(c, 0.);
  float x = gl_FragCoord.x / R.x;
  float outside = max(smoothstep(-.03, .25, B.x - x), smoothstep(-.03, .25, x - B.y));
  float cap = mix(.042, .1, outside);
  float lum = dot(pow(c, vec3(2.2)), vec3(.2126, .7152, .0722));
  // Compresses the brightness but keeps the light and dark of the cover apart
  float lim = cap * pow(min(lum * E, 1.), .62);
  c *= pow(lim / max(lum, 1e-5), 1. / 2.2);
  // Still grain, so that dark gradients show no steps
  return min(c, .85) + (h1(gl_FragCoord.xy) - .5) / 200.;
}
vec3 scene(vec2 uv, vec2 p);
void main() {
  vec2 uv = gl_FragCoord.xy / R;
  outColor = vec4(finish(scene(uv, (gl_FragCoord.xy - .5 * R) / R.y)), 1.);
}
`;

  // Every scene is made from the album cover itself, which has to stay recognisable
  const SCENES = {
    // A slow camera over the blurred cover
    pan: `vec3 scene(vec2 uv, vec2 p) {
      float w = max(R.x / R.y, 1.), part = mix(.58, .9, .5 + .5 * sin(T * .1 + S.x * 6.)) / w;
      vec2 at = vec2(.5, .6) + vec2((.98 - part * w) * .5 * sin(T * .065 + S.y * 6.), .09 * cos(T * .07 + S.z * 6.));
      return pic(at + rot(.05 * sin(T * .09 + S.w * 6.)) * p * part, 1.7) * (.82 + .25 * uv.y);
    }`,
    // Curtains of light drawn out of the cover's own columns
    aurora: `vec3 scene(vec2 uv, vec2 p) {
      vec2 u = frame(p);
      vec3 c = pic(u, 2.) * .4;
      float side = S.x < .5 ? -1. : 1.;
      for (int i = 0; i < 3; i++) {
        float n = float(i), sd = S.y * 40. + n * 13.7;
        float x = p.x * side + .17 * sin(p.y * 2.5 + T * .14 + n);
        float d = p.y + .42 - n * .2 - .62 * (noise(vec2(x * 1.1 + sd, T * .07 + n)) - .5) - x * .12;
        float body = smoothstep(-.02, .07, d) * exp(-max(d, 0.) * (3.1 - n * .4));
        float ray = mix(noise(vec2(x * 17. + sd + T * .1, T * .16)), noise(vec2(x * 5. - sd - T * .08, T * .13)), .5);
        c += pic(vec2(u.x + .1 * (ray - .5), .3 + n * .2), 4.) * body * (.06 + 1.5 * ray * ray);
      }
      return c;
    }`,
    // The cover soaking through paper like ink
    ink: `vec3 scene(vec2 uv, vec2 p) {
      vec2 u = frame(p), q = rot(S.x * 6.28) * p * (1.25 + S.y * .5) + S.zw * 30.;
      float t = T * .019;
      vec2 a = vec2(fbm(q + vec2(0., t)), fbm(q + vec2(5.2, 1.3 - t)));
      vec2 b = vec2(fbm(q + 2.4 * a + vec2(1.7 - t, 9.2)), fbm(q + 2.4 * a + vec2(8.3, 2.8 + t)));
      float f = fbm(q + 2. * b), edge = .43 + .055 * sin(T * .1 + S.x * 6.), m = smoothstep(edge - .1, edge + .1, f);
      vec3 c = pic(u + (b - .5) * .025, mix(4.5, 1., m));
      return c * mix(.07, 1., m) + c * .5 * smoothstep(.1, 0., abs(f - edge));
    }`,
    // Out-of-focus lights that take their colour from the cover behind them
    bokeh: `vec3 scene(vec2 uv, vec2 p) {
      vec3 c = pic(frame(p), 2.5) * .42;
      float w = R.x / R.y;
      for (int i = 0; i < 22; i++) {
        float n = float(i);
        vec2 h = h2(vec2(n * 7.1 + S.x * 90., S.y * 70. + n)), g = h2(vec2(S.z * 50. + n, n * 3.3));
        float depth = .35 + .65 * g.x, r = mix(.035, .19, g.x * g.x);
        float life = T * mix(.018, .032, g.y) + h.y, cyc = floor(life), f = life - cyc;
        vec2 o = h2(vec2(cyc * 3.1 + n, S.w * 60. + n));
        vec2 pos = vec2((o.x - .5) * (w + .3), o.y - .5 + (f - .5) * .75 * depth);
        pos.x += .09 * sin(T * .16 * depth + n);
        float d = length(p - pos), e = mix(.006, .03, abs(g.x - .45) * 1.8);
        float disc = 1. - smoothstep(r - e, r + e, d), rim = disc * smoothstep(r * .72, r, d);
        vec3 k = pic(frame(pos), 5.) + .12;
        c += k * (disc * .5 + rim * .45) * smoothstep(0., .3, f) * smoothstep(1., .7, f) * mix(1.4, .7, g.x);
      }
      return c;
    }`,
    // The cover printed on silk
    silk: `float fold(vec2 q) {
      float t = T * .06;
      q.x += .5 * noise(q * vec2(.9, .7) + vec2(t, S.y * 20.)) + .16 * sin(q.y * 1.7 + t);
      float a = sin(q.x * 5.2 + 1.8 * noise(q * vec2(1.4, .5) - vec2(0., t)));
      return .62 * a + .24 * sin(q.x * 11. - q.y * 1.1 + 2.5 * noise(q * .8 + 9.));
    }
    vec3 scene(vec2 uv, vec2 p) {
      mat2 m = rot(mix(-.95, .95, S.x));
      vec2 q = m * p + S.zw * 12.;
      float e = .004, f = fold(q);
      vec2 g = vec2(fold(q + vec2(e, 0.)) - f, fold(q + vec2(0., e)) - f) / e;
      vec3 n = normalize(vec3(-g * .21, 1.));
      float a = .8 + .6 * sin(T * .12);
      vec3 l = normalize(vec3(cos(a), sin(a), .75));
      float dif = max(dot(n, l), 0.), sp = pow(max(dot(n, normalize(l + vec3(0., 0., 1.))), 0.), 26.);
      return pic(frame(p) + g * m * .0065, 1.3) * (.07 + 1.35 * dif * dif) + C3 * sp * .24;
    }`,
    // The cover drawn with thousands of slowly twinkling stars
    stars: `vec3 scene(vec2 uv, vec2 p) {
      float wave = 1. + .55 * sin(dot(p, vec2(cos(S.x * 6.28), sin(S.x * 6.28))) * 4.5 - T * .4);
      vec3 c = pic(frame(p), 3.) * (.26 + .12 * wave);
      for (int i = 0; i < 2; i++) {
        float n = float(i), k = 46. - n * 20.;
        vec2 g = rot((S.x - .5) * 1.5 + n * .6) * p * k + vec2(T * .12, T * .07) * (1. + n) + S.zw * 40., id = floor(g), h = h2(id + n * 31.);
        vec2 away = fract(g) - .5 - (h - .5) * .5;
        vec3 col = pic(frame(p - away / k), 4.);
        float lum = dot(col, vec3(.3, .6, .1)), size = (.05 + .17 * lum) * mix(.45, 1.1, h.x);
        float d = length(away), tw = (.7 + .3 * sin(T * mix(.4, .8, h.y) + h.x * 40.)) * wave;
        c += (col * 1.5 + .15 * lum) * tw * (smoothstep(size, size * .3, d) + .3 * exp(-d * 6.) * lum);
      }
      return c;
    }`,
    // Mountain ridges cut out of the cover, passing at different speeds
    ridges: `vec3 scene(vec2 uv, vec2 p) {
      vec2 u = frame(p);
      vec3 c = pic(u, 1.6);
      float dir = S.w < .5 ? -1. : 1.;
      for (int i = 0; i < 5; i++) {
        float n = float(i), z = n / 4.;
        float x = p.x * mix(2.4, 1.05, z) + dir * T * mix(.014, .055, z * z) + n * 19.1 + S.z * 50.;
        float h = .2 - n * .135 + .025 * sin(T * .13 + n * 1.7) + .3 * (fbm(vec2(x, n * 3.7)) - .5) * mix(.7, 1.25, z);
        float m = smoothstep(.0025, -.0025, p.y - h), depth = h - p.y;
        vec3 k = pic(u + vec2(dir * (.05 + .05 * n) + .035 * sin(T * .1 + n * 1.3), .04 + .03 * n + .02 * cos(T * .08 + n)), 1.6 + z);
        k *= mix(.8, .3, z) * (.65 + .6 * exp(-max(depth, 0.) * 14.));
        c = mix(c * mix(1., .72, smoothstep(.05, 0., -depth) * (1. - m)), k, m);
      }
      return c;
    }`,
    // The cover seen through a window with raindrops
    rain: `vec3 drops(vec2 p, float k, float seed) {
      vec2 g = p * k, id = floor(g), f = fract(g) - .5, h = h2(id + seed);
      float life = T * mix(.025, .05, h.y) + h.x * 9., cyc = floor(life), a = life - cyc;
      vec2 o = h2(id + seed + cyc * 1.7);
      float r = mix(.08, .3, o.x * o.x) * smoothstep(0., .25, a) * step(.3, o.y);
      vec2 v = f - (h2(id * 1.3 + cyc) - .5) * .38;
      v.y *= .86; v.x += .06 * noise(p * k * 2.);
      float m = smoothstep(r, r * .8, length(v)) * smoothstep(1., .8, a);
      return vec3(v / max(r, .01) * m, m);
    }
    vec3 runner(vec2 p, float seed) {
      vec2 k = vec2(5., 1.), g = p * k; float id = floor(g.x), h = h1(vec2(id, seed));
      float t = T * .045 * (.6 + h) + h * 7., cyc = floor(t), a = t - cyc, on = step(.3, h1(vec2(id + cyc * 3., seed + 2.)));
      float y = .65 - 1.45 * (a + .035 * sin(a * 30. + h * 9.));
      float x = (fract(g.x) - .5) / k.x - (h1(vec2(id, cyc)) - .5) * .1 - .008 * sin(p.y * 11. + h * 40.);
      vec2 v = vec2(x, (p.y - y) * .72); float r = .015 + .008 * h;
      float m = smoothstep(r, r * .75, length(v)) * on;
      float trail = on * smoothstep(r * .7, 0., abs(x)) * step(y, p.y) * smoothstep(.45, 0., p.y - y) * .5;
      return vec3(v / r * m, max(m, trail * .5));
    }
    vec3 scene(vec2 uv, vec2 p) {
      vec2 u = frame(p);
      vec3 back = pic(u, 2.8) * .72;
      vec3 a = drops(p, 7., S.z * 40.), d = drops(p + 3.3, 15., S.w * 40. + 7.), r = runner(p, S.x * 30.);
      vec3 q = a.z > d.z ? a : d; if (r.z > q.z) q = r;
      vec3 lens = pic(u - q.xy * .2, 2.) * 1.15 + C3 * (.5 * pow(max(dot(q.xy, vec2(-.5, .7)), 0.), 3.) + .04);
      lens *= .6 + .5 * smoothstep(1.1, .3, length(q.xy + vec2(0., .25)));
      return mix(back, lens, q.z);
    }`,
    // Shafts of light falling across the cover, with floating dust
    shafts: `vec3 scene(vec2 uv, vec2 p) {
      vec2 u = frame(p);
      if (S.x < .5) p.x = -p.x;
      vec2 src = vec2(-.75 - S.y * .35, .85), v = p - src;
      float a = atan(v.y, v.x), d = length(v), t = T * .034;
      a += .14 * sin(T * .09 + S.w * 6.);
      float ray = noise(vec2(a * 9. + t + S.z * 20., S.w * 9.)) * .6 + noise(vec2(a * 23. - t * 1.6, 4. + t)) * .4;
      ray = smoothstep(.36, .8, ray) * exp(-d * .35);
      vec3 c = pic(u, 1.5) * (.18 + 1.55 * ray) + C3 * ray * .2;
      for (int i = 0; i < 2; i++) {
        float k = 6. + 6. * float(i);
        vec2 g = p * k + vec2(T * .09, -T * .06) * (1. + float(i)) + 7. * float(i), id = floor(g), h = h2(id + S.w * 20.);
        vec2 f = fract(g) - .5 - (h - .5) * .6;
        float r = .018 + .05 * h.x * h.x;
        c += C3 * smoothstep(r, r * .2, length(f)) * step(.5, h.y) * (.1 + ray) * .7;
      }
      return c;
    }`,
    // The cover lying under water, with slow rings
    ripples: `vec3 scene(vec2 uv, vec2 p) {
      vec2 g = vec2(0.); float w = R.x / R.y;
      for (int i = 0; i < 5; i++) {
        float n = float(i), life = T * .022 + n / 5. + S.x, cyc = floor(life), f = life - cyc;
        vec2 o = (h2(vec2(cyc * 5.3 + n, S.y * 80. + n)) - .5) * vec2(w, 1.);
        vec2 v = p - o; float d = length(v) + 1e-3, front = f * 1.25;
        float env = exp(-pow((d - front) * 7.5, 2.)) * smoothstep(0., .12, f) * smoothstep(1., .55, f);
        g += v / d * cos((d - front) * 40.) * env;
      }
      g += .5 * (vec2(noise(p * 3.2 + T * .12), noise(p * 3.2 + 9. - T * .1)) - .5);
      vec3 n = normalize(vec3(-g * .5, 1.));
      float sp = pow(max(dot(n, normalize(vec3(-.35, .5, .9))), 0.), 34.);
      return pic(frame(p) + g * .019, 1.6) * (.72 + .55 * g.y) + C3 * sp * .28;
    }`,
    // Pictures cut from the cover, hung over the cover itself
    collage: `vec3 scene(vec2 uv, vec2 p) {
      vec3 c = pic(frame(p), 3.4) * .42;
      float w = R.x / R.y;
      for (int i = 0; i < 6; i++) {
        float n = float(i); vec2 h = h2(vec2(n * 3.7 + S.x * 50., S.y * 50. + n)), g = h2(vec2(S.z * 40. + n * 5.1, n));
        float side = i % 2 == 0 ? -1. : 1.;
        vec2 o = vec2(side * w * mix(.27, .45, h.x), mix(.33, -.33, (floor(n * .5) + .5 * h.y + .25) / 3.));
        o += vec2(sin(T * .1 + n * 2.), cos(T * .085 + n)) * .055;
        vec2 half2 = vec2(mix(.13, .24, g.x), mix(.12, .2, g.y)), q = p - o, d2 = abs(q) - half2;
        float d = max(d2.x, d2.y);
        c *= 1. - .5 * smoothstep(.05, 0., d);
        vec2 focus = mix(vec2(.3), vec2(.7), h2(vec2(n, S.w * 30.))) + .04 * 2.4 * vec2(sin(T * .075 + n), cos(T * .06 + n));
        c = mix(c, pic(focus + q * mix(.7, 1.3, h.y), 1.) * .95, smoothstep(.0015, -.0015, d));
      }
      return c;
    }`,
    // Contour lines that follow the light and dark of the cover
    contour: `vec3 scene(vec2 uv, vec2 p) {
      vec2 u = frame(p);
      vec3 k = pic(u, 4.) * .4 + (pic(u + vec2(.02, .01), 4.) + pic(u - vec2(.02, .01), 4.) + pic(u + vec2(-.01, .02), 4.)) * .2;
      float h = dot(k, vec3(.3, .6, .1)) * 11. + (noise(p * 2.2 + S.xy * 30. + T * .02) + .4 * noise(p * 5. - T * .03)) * 3.6 + T * .07;
      float w = max(fwidth(h), 1e-4), id = floor(h + .5);
      float ln = 1. - smoothstep(.6, 1.7, abs(h - id) / w), major = step(abs(mod(id, 4.)), .5);
      ln *= smoothstep(.7, .3, w);
      vec3 c = pic(u, 2.) * (.34 + .42 * fract(h + .5));
      return c + (pic(u, 4.) + C3 * .35) * ln * mix(.35, .7, major);
    }`,
    // The cover on folded paper, under a light that moves round slowly
    facets: `vec3 scene(vec2 uv, vec2 p) {
      vec2 q = (rot(S.x * 3.) * p) * (2.5 + S.y) + S.zw * 30. + T * .012;
      vec2 i = floor(q), f = fract(q), best = vec2(0.); float d1 = 9., d2 = 9.;
      for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
        vec2 g = vec2(x, y), o = h2(i + g);
        float d = length(g + .12 + .76 * o - f);
        if (d < d1) { d2 = d1; d1 = d; best = i + g; } else if (d < d2) d2 = d;
      }
      vec2 h = h2(best + 41.); float side = atan(q.y - best.y - .5, q.x - best.x - .5);
      vec2 k = h2(best * 1.7 + floor((side / 6.2832 + h.x) * 5.) * 3.1);
      vec3 n = normalize(vec3((k - .5) * 1.7, 1.));
      float a = T * .11 + S.w * 6.28;
      float l = max(dot(n, normalize(vec3(cos(a), sin(a), .8))), 0.);
      vec3 c = pic(frame(p) + (k - .5) * .045 + .012 * sin(T * .17 + k.yx * 6.), 1.4) * (.12 + 1.3 * l * l) + C3 * .14 * pow(l, 12.);
      return c + C3 * .05 * (1. - smoothstep(.0, .035, d2 - d1));
    }`,
    // The cover behind reeded glass
    reeded: `vec3 scene(vec2 uv, vec2 p) {
      float tilt = S.x < .5 ? 0. : (S.x - .75) * 1.1, k = mix(9., 16., S.y);
      vec2 q = rot(tilt) * p; float x = q.x * k + T * .055, f = fract(x) - .5;
      vec2 u = frame(p + vec2(f * (1.9 + .8 * sin(T * .13)) / k, 0.) * rot(tilt));
      float shade = .62 + .5 * cos(f * 3.14159) - .22 * f;
      float glint = smoothstep(.06, 0., abs(f + .3)) * (.35 + .65 * noise(vec2(floor(x) * 3.7, q.y * 1.4 + T * .12)));
      return pic(u, 1.6) * shade + C3 * glint * .1;
    }`,
  };
  const DRIFT = 'drift';
  const STYLES = Object.keys(SCENES);

  // Colours for songs whose cover has none to offer: [main, second, third, light]
  const FALLBACK_PALETTES = [
    [[52, 96, 156], [28, 44, 92], [98, 74, 150], [160, 200, 232]],
    [[150, 82, 60], [70, 36, 52], [178, 122, 62], [240, 206, 160]],
    [[40, 124, 116], [20, 56, 74], [92, 140, 84], [184, 226, 204]],
    [[128, 66, 120], [48, 34, 86], [184, 88, 98], [236, 190, 206]],
  ];

  function rgbToHsl([r, g, b]) {
    r /= 255; g /= 255; b /= 255;
    const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min, l = (max + min) / 2;
    if (!d) return [0, 0, l];
    const h = max === r ? ((g - b) / d + 6) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
    return [h / 6, d / (1 - Math.abs(2 * l - 1)), l];
  }

  function hslToRgb(h, s, l) {
    const f = (n) => {
      const k = (n + h * 12) % 12;
      return 255 * (l - s * Math.min(l, 1 - l) * Math.max(-1, Math.min(k - 3, 9 - k, 1)));
    };
    return [f(0), f(8), f(4)];
  }

  // Up to three different colours of the cover plus a light one. A black and white cover stays so.
  function paletteFromPixels(data) {
    const bins = new Map();
    for (let i = 0; i < data.length; i += 4) {
      const [h, s, l] = rgbToHsl([data[i], data[i + 1], data[i + 2]]);
      const chroma = s * (1 - Math.abs(2 * l - 1));
      const grey = chroma < 0.08;
      const key = grey ? `g${Math.min(3, Math.floor(l * 4))}` : `c${Math.floor(h * 16)}`;
      const w = grey ? 0.25 : 0.3 + chroma * 1.5;
      const bin = bins.get(key) || { w: 0, r: 0, g: 0, b: 0 };
      bin.w += w; bin.r += data[i] * w; bin.g += data[i + 1] * w; bin.b += data[i + 2] * w;
      bins.set(key, bin);
    }
    const ranked = [...bins.values()].sort((a, b) => b.w - a.w)
      .map((b) => rgbToHsl([b.r / b.w, b.g / b.w, b.b / b.w]));
    if (!ranked.length) return null;
    const picked = [];
    for (const c of ranked) {
      const far = picked.every((o) => {
        const dh = Math.abs(o[0] - c[0]);
        return Math.min(dh, 1 - dh) > 0.07 || Math.abs(o[1] - c[1]) > 0.35;
      });
      if (far) picked.push(c);
      if (picked.length === 3) break;
    }
    const main = picked[0];
    const second = picked[1] || [(main[0] + 0.06) % 1, main[1], main[2]];
    const third = picked[2] || [(main[0] + 0.93) % 1, main[1] * 0.9, main[2]];
    const tone = ([h, s, l], lo, hi) => hslToRgb(h, Math.min(0.85, s), Math.min(hi, Math.max(lo, l)));
    return [
      tone(main, 0.38, 0.6),
      tone(second, 0.26, 0.42),
      tone(third, 0.4, 0.6),
      hslToRgb(main[0], Math.min(0.7, main[1]), 0.8),
    ];
  }

  let canvas = null;
  let root = null;
  let gl = null;
  let parallelCompile = null;
  let failed = false;
  const programs = new Map();

  let enabled = false;
  let visible = false;
  let lyricsMode = true;
  let onScreen = true;
  let screenTimer = 0;
  let onImageNeeded = () => {};

  // layers[0] is on screen; layers[1], when there is one, is fading in over it
  let layers = [];
  let current = null; // { key, style }
  let request = 0;
  let queued = null;
  let pendingCover = null;
  let bag = [];

  let raf = 0;
  let timer = 0;
  let last = 0;
  let quality = 1;
  let slowFrames = 0;
  let offTimer = 0;
  let resizeObserver = null;
  let box = [0.2, 0.8];
  let boxTarget = [0.2, 0.8];
  let sizeDirty = true;

  function initGl() {
    if (gl || failed) return !!gl;
    canvas = document.getElementById('nowPlayingBackdropCanvas');
    root = canvas && canvas.parentElement;
    if (!canvas) { failed = true; return false; }
    // Without a graphics card the scenes would load the CPU, which the audio needs
    gl = canvas.getContext('webgl2', {
      alpha: true, antialias: false, depth: false, stencil: false,
      powerPreference: 'low-power', failIfMajorPerformanceCaveat: true,
    });
    if (!gl) { failed = true; return false; }
    canvas.addEventListener('webglcontextlost', (e) => {
      e.preventDefault();
      failed = true;
      gl = null;
      programs.clear();
      layers = [];
      if (current) current.style = DRIFT;
      stopLoop();
      showCover();
      refresh();
    });
    parallelCompile = gl.getExtension('KHR_parallel_shader_compile');
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.CONSTANT_ALPHA, gl.ONE_MINUS_CONSTANT_ALPHA);
    if (typeof ResizeObserver === 'function') {
      resizeObserver = new ResizeObserver(() => { sizeDirty = true; });
      resizeObserver.observe(root);
      const lyrics = document.getElementById('nowPlayingLyricsContainer');
      if (lyrics) resizeObserver.observe(lyrics);
    }
    return true;
  }

  const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  // Compiles in the background where the driver allows it, so the interface does not stop
  async function loadProgram(style) {
    if (programs.has(style)) return programs.get(style);
    const context = gl;
    const make = (type, source) => {
      const shader = context.createShader(type);
      context.shaderSource(shader, source);
      context.compileShader(shader);
      return shader;
    };
    const program = context.createProgram();
    const vs = make(context.VERTEX_SHADER, VERTEX);
    const fs = make(context.FRAGMENT_SHADER, COMMON + SCENES[style]);
    context.attachShader(program, vs);
    context.attachShader(program, fs);
    context.bindAttribLocation(program, 0, 'a');
    context.linkProgram(program);
    if (parallelCompile) {
      while (gl === context && !context.getProgramParameter(program, parallelCompile.COMPLETION_STATUS_KHR)) await wait(30);
    }
    if (gl !== context) return null;
    if (!context.getProgramParameter(program, context.LINK_STATUS)) {
      console.warn('[Backdrop]', style, context.getShaderInfoLog(fs) || context.getProgramInfoLog(program));
      context.deleteProgram(program);
      programs.set(style, null);
      return null;
    }
    context.deleteShader(vs);
    context.deleteShader(fs);
    const u = {};
    for (const name of ['R', 'T', 'S', 'C0', 'C1', 'C2', 'C3', 'B', 'K', 'E']) u[name] = context.getUniformLocation(program, name);
    const entry = { program, u };
    programs.set(style, entry);
    return entry;
  }

  function loadImage(url) {
    return new Promise((resolve) => {
      if (!url) { resolve(null); return; }
      const image = new Image();
      if (/^https?:/i.test(url)) image.crossOrigin = 'anonymous';
      const giveUp = setTimeout(() => resolve(null), COVER_WAIT_MS);
      image.onload = () => { clearTimeout(giveUp); resolve(image); };
      image.onerror = () => { clearTimeout(giveUp); resolve(null); };
      image.src = url;
    });
  }

  // The same 360 px file as the picture on screen, through the player's cover server where needed
  function coverUrl(src) {
    if (typeof buildSampleableCoverUrl !== 'function') return src;
    return /^https?:/i.test(src) ? buildSampleableCoverUrl(src).replace(/([?&])size=64\b/, '$1size=360') : src;
  }

  async function loadCover(src) {
    let palette = null;
    let exposure = 1.6;
    const surface = document.createElement('canvas');
    surface.width = surface.height = 512;
    const ctx = surface.getContext('2d');
    if (src && !src.startsWith('data:image/svg')) {
      const image = await loadImage(coverUrl(src));
      if (image) {
        try {
          const side = Math.min(image.naturalWidth, image.naturalHeight);
          ctx.imageSmoothingQuality = 'high';
          ctx.drawImage(image, (image.naturalWidth - side) / 2, (image.naturalHeight - side) / 2, side, side, 0, 0, 512, 512);
          const small = document.createElement('canvas');
          small.width = small.height = 64;
          const smallCtx = small.getContext('2d', { willReadFrequently: true });
          smallCtx.drawImage(surface, 0, 0, 64, 64);
          const { data } = smallCtx.getImageData(0, 0, 64, 64);
          palette = paletteFromPixels(data);
          const lums = [];
          for (let i = 0; i < data.length; i += 4) {
            lums.push(0.2126 * (data[i] / 255) ** 2.2 + 0.7152 * (data[i + 1] / 255) ** 2.2 + 0.0722 * (data[i + 2] / 255) ** 2.2);
          }
          lums.sort((x, y) => x - y);
          exposure = Math.min(6, 1 / Math.max(0.05, lums[Math.floor(lums.length * 0.95)]));
        } catch (e) { palette = null; }
      }
    }
    if (!palette) {
      palette = FALLBACK_PALETTES[Math.floor(Math.random() * FALLBACK_PALETTES.length)];
      const css = palette.map((c) => `rgb(${c.map(Math.round).join(',')})`);
      const base = ctx.createLinearGradient(0, 0, 512, 512);
      base.addColorStop(0, css[1]); base.addColorStop(0.5, css[0]); base.addColorStop(1, css[2]);
      ctx.fillStyle = base;
      ctx.fillRect(0, 0, 512, 512);
      const light = ctx.createRadialGradient(350, 150, 0, 350, 150, 210);
      light.addColorStop(0, css[3]); light.addColorStop(1, 'transparent');
      ctx.fillStyle = light;
      ctx.fillRect(0, 0, 512, 512);
    }
    return { surface, exposure, colors: palette.map((c) => c.map((v) => v / 255)) };
  }

  function makeTexture(surface) {
    const texture = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, surface);
    gl.generateMipmap(gl.TEXTURE_2D);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return texture;
  }

  // Goes through all styles before one comes back, and never shows the same one twice in a row
  function nextStyle() {
    if (!initGl()) return DRIFT;
    const previous = current && current.style;
    if (!bag.length) {
      bag = STYLES.slice();
      for (let i = bag.length - 1; i > 0; i--) {
        const j = Math.floor(Math.random() * (i + 1));
        [bag[i], bag[j]] = [bag[j], bag[i]];
      }
      if (bag[bag.length - 1] === previous) bag.unshift(bag.pop());
    }
    return bag.pop();
  }

  function showCover() {
    if (!pendingCover) return;
    const { src, fallback } = pendingCover;
    pendingCover = null;
    const el = document.getElementById('nowPlayingBackdropImg');
    if (!el) return;
    el.onerror = () => { el.onerror = null; el.src = fallback; };
    el.src = src;
  }

  const fading = () => layers.length > 1;
  const settledScene = () => layers.length === 1 && layers[0].style !== DRIFT;

  async function addLayer(style, src, seconds) {
    const id = ++request;
    let layer = { style: DRIFT };
    if (style !== DRIFT && initGl()) {
      const [entry, cover] = await Promise.all([loadProgram(style), loadCover(src)]);
      if (id !== request || !gl) return;
      if (entry) {
        layer = {
          style, entry, colors: cover.colors, exposure: cover.exposure, texture: makeTexture(cover.surface),
          seed: [Math.random(), Math.random(), Math.random(), Math.random()],
          time: Math.random() * 400,
        };
      } else if (current) {
        current.style = DRIFT;
      }
    }
    if (!layers.length) layers = [{ style: DRIFT }];
    if (layer.style === DRIFT) {
      showCover();
      if (!settledScene()) { refresh(); return; }
    }
    layers.push(Object.assign(layer, { alpha: 0, seconds }));
    refresh();
  }

  function transition(style, src, seconds) {
    // One slow fade at a time: skipping through songs only shows the last one
    if (fading()) { queued = { style, src, seconds }; return; }
    addLayer(style, src, seconds);
  }

  function dropLayer(layer) {
    if (layer.texture && gl) gl.deleteTexture(layer.texture);
  }

  function reset() {
    request++;
    queued = null;
    layers.forEach(dropLayer);
    layers = [];
    if (gl) { gl.clearColor(0, 0, 0, 0); gl.clear(gl.COLOR_BUFFER_BIT); }
  }

  // Shows or hides the cover, starts or stops the drawing: everything follows from the state here
  function refresh() {
    const hideImage = enabled && settledScene();
    if (canvas) canvas.style.display = (enabled || offTimer) && layers.some((l) => l.style !== DRIFT) ? 'block' : 'none';
    if (root) {
      root.classList.toggle('is-scene', hideImage);
      root.classList.toggle('is-leaving', !!offTimer);
    }
    onImageNeeded(!hideImage && onScreen);
    watchScreen();
    const run = enabled && visible && onScreen && !document.hidden && !!gl && (fading() || (lyricsMode && settledScene()));
    if (run) startLoop(); else stopLoop();
  }

  // WebView2 does not tell the page when the window is minimized or covered, so ask the player
  function watchScreen() {
    const ask = window.electronAPI && window.electronAPI.isOnScreen;
    const watch = enabled && visible && typeof ask === 'function';
    if (!watch) {
      clearTimeout(screenTimer);
      screenTimer = 0;
      onScreen = true;
    } else if (!screenTimer) {
      const check = async () => {
        const seen = await ask().catch(() => true);
        if (!screenTimer) return;
        screenTimer = setTimeout(check, ON_SCREEN_CHECK_MS);
        if (seen !== onScreen) { onScreen = seen; refresh(); }
      };
      screenTimer = setTimeout(check, ON_SCREEN_CHECK_MS);
    }
  }

  function startLoop() {
    if (raf || timer) return;
    last = 0;
    raf = requestAnimationFrame(frame);
  }

  function stopLoop() {
    cancelAnimationFrame(raf);
    clearTimeout(timer);
    raf = timer = 0;
  }

  function measure() {
    sizeDirty = false;
    const rect = root.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const width = Math.round(Math.min(MAX_WIDTH, rect.width) * quality);
    const height = Math.round(width * rect.height / rect.width);
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    const lyrics = document.getElementById('nowPlayingLyricsContainer');
    const area = lyrics && lyrics.getBoundingClientRect();
    if (area && area.width) {
      boxTarget = [(area.left - rect.left) / rect.width, (area.right - rect.left) / rect.width];
    }
  }

  function drawLayer(layer, alpha) {
    gl.blendColor(0, 0, 0, alpha);
    if (layer.style === DRIFT) {
      // Fade what is there to transparent
      gl.blendFunc(gl.ZERO, gl.ONE_MINUS_CONSTANT_ALPHA);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
      gl.blendFunc(gl.CONSTANT_ALPHA, gl.ONE_MINUS_CONSTANT_ALPHA);
      return;
    }
    const { program, u } = layer.entry;
    gl.useProgram(program);
    gl.bindTexture(gl.TEXTURE_2D, layer.texture);
    gl.uniform2f(u.R, canvas.width, canvas.height);
    gl.uniform1f(u.T, layer.time);
    gl.uniform4fv(u.S, layer.seed);
    gl.uniform3fv(u.C0, layer.colors[0]);
    gl.uniform3fv(u.C1, layer.colors[1]);
    gl.uniform3fv(u.C2, layer.colors[2]);
    gl.uniform3fv(u.C3, layer.colors[3]);
    gl.uniform2fv(u.B, box);
    gl.uniform1i(u.K, 0);
    gl.uniform1f(u.E, layer.exposure);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  function draw() {
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    layers.forEach((layer, i) => {
      if (i === 0 && layer.style === DRIFT) return;
      const a = i === 0 ? 1 : layer.alpha;
      drawLayer(layer, a * a * (3 - 2 * a));
    });
  }

  function frame(now) {
    raf = 0;
    if (!gl) return;
    const gap = last ? now - last : FRAME_MS;
    last = now;
    // A machine that cannot keep up gets a smaller picture
    slowFrames = gap > 60 && gap < 500 ? slowFrames + 1 : Math.max(0, slowFrames - 0.5);
    if (slowFrames > 40 && quality > 0.4) { quality *= 0.7; slowFrames = 0; sizeDirty = true; }
    const dt = Math.min(gap, 100) / 1000;
    if (sizeDirty) measure();
    box = box.map((v, i) => v + (boxTarget[i] - v) * Math.min(1, dt * 1.2));
    for (const layer of layers) if (layer.style !== DRIFT) layer.time += dt;
    if (fading()) {
      const top = layers[1];
      top.alpha = Math.min(1, top.alpha + dt / top.seconds);
      if (top.alpha >= 1) {
        dropLayer(layers.shift());
        if (settledScene()) showCover(); // the new scene hides the image, so the swap is not seen
        if (queued) {
          const next = queued;
          queued = null;
          addLayer(next.style, next.src, next.seconds);
        }
        draw();
        refresh();
        if (!raf && !timer) return;
        stopLoop();
      } else draw();
    } else draw();
    timer = setTimeout(() => {
      timer = 0;
      raf = requestAnimationFrame(frame);
    }, Math.max(0, FRAME_MS - (performance.now() - now) - 4));
  }

  document.addEventListener('visibilitychange', refresh);

  window.RooLyricsBackdrop = {
    styles: STYLES,
    // onImage(needed): whether the cover picture is on screen and may move
    configure(onImage) { onImageNeeded = onImage; },
    setTrack(key, src, fallback) {
      const songChanged = !current || current.key !== key;
      const coverChanged = !current || current.src !== src;
      if (!songChanged && !coverChanged) return;
      if (!visible) reset(); // the window was closed: start afresh, without the long fade
      const opening = !layers.length;
      pendingCover = { src, fallback };
      if (!enabled) {
        current = { key, src, style: null };
        showCover();
        return;
      }
      const style = songChanged || !current.style ? nextStyle() : current.style;
      current = { key, src, style };
      // While the picture is on screen it changes only once the new scene covers it
      if (opening || settledScene() || (style === DRIFT && !fading())) showCover();
      transition(style, src, opening ? FADE_OPEN_S : FADE_SONG_S);
    },
    setEnabled(on) {
      if (enabled === !!on) return;
      enabled = !!on;
      clearTimeout(offTimer);
      if (offTimer) reset();
      offTimer = 0;
      if (!enabled) {
        // The scene fades out over the cover
        showCover();
        offTimer = setTimeout(() => { offTimer = 0; reset(); refresh(); }, OFF_MS);
      } else if (current && !layers.length) {
        if (!current.style) current.style = nextStyle();
        transition(current.style, current.src, FADE_OPEN_S);
      }
      refresh();
    },
    setVisible(on) {
      visible = !!on;
      if (visible) sizeDirty = true;
      refresh();
    },
    setLyricsMode(on) {
      lyricsMode = !!on;
      refresh();
    },
    coversImage: () => enabled && settledScene(),
    // For previews and measurements
    preview(style, src) {
      current = { key: `preview:${style}`, src, style };
      transition(style, src, FADE_OPEN_S);
    },
    state: () => ({ style: current && current.style, fading: fading(), running: !!(raf || timer), quality, layers }),
  };
})();
