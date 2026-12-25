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
// contrast with any cover. The cover is only moved, turned, scaled, cropped, blurred and lit, never
// bent or stretched. The picture is small (at most 1280 px wide) and drawn 30 times a second.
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
// The cover filling the screen, as a camera sees it. zoom: how much of its width is visible (up to 1),
// look: -1..1 towards its edges. It never shows anything beyond the edges.
vec2 shot(vec2 p, float zoom, vec2 look, float turn) {
  float a = R.x / R.y, part = zoom / max(a, 1.), c = cos(turn), s = abs(sin(turn));
  vec2 room = max(.5 - .5 * part * vec2(a * c + s, c + a * s), 0.);
  return .5 + look * room + rot(turn) * p * part;
}
// A calm camera for the scenes in which the light does the moving
vec2 view(vec2 p) {
  return shot(p, .84 + .13 * sin(T * .085 + S.z * 6.), vec2(.9 * sin(T * .07 + S.x * 6.), .25 + .6 * cos(T * .06 + S.y * 6.)), .025 * sin(T * .06 + S.w * 6.));
}
// The enlarged, blurred cover behind whole covers
vec3 base(vec2 p) {
  return pic(shot(p, .8, vec2(sin(T * .06 + S.x * 6.), cos(T * .05 + S.y * 6.)), 0.), 4.) * .4;
}
// Lays the whole cover with its shadow over c. o: centre, h: half its side
void put(inout vec3 c, vec2 p, vec2 o, float h, float turn, float blur, float light) {
  vec2 q = rot(turn) * (p - o), d = max(abs(rot(turn) * (p - o + vec2(0., h * .09))) - h * .93, 0.);
  c *= 1. - .72 * exp(-dot(d, d) / (h * h * .035));
  float soft = .0012 + .004 * h * (exp2(blur) - 1.), m = smoothstep(soft, -soft, max(abs(q.x), abs(q.y)) - h);
  c = mix(c, pic(.5 + q * .5 / h, max(log2(256. / (h * R.y)), 0.) + blur) * light, m);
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

  // Every scene shows the album cover, and never bends it: the place on the cover that is passed to
  // pic() must be p moved, turned and scaled equally in both directions, the same for the whole
  // picture. Only shot(), view() and put() place it. Everything else in a scene is light, shadow
  // or something in front of the cover.
  const SCENES = {
    // Close-ups and wide shots of the cover that dissolve into each other
    details: `vec3 take(vec2 p, float k, float age) {
      vec2 h = h2(vec2(k * 3.7 + S.x * 50., S.y * 50. + k)), g = h2(vec2(S.z * 40. + k, k * 2.3));
      float wide = mod(k, 2.), zoom = mix(mix(.42, .55, g.x), .84, wide), way = g.y < .5 ? -1. : 1.;
      vec2 from = (h - .5) * 1.5, to = from + normalize(vec2(way, h.y - .5)) * .75;
      to = clamp(to, -1., 1.);
      return pic(shot(p, zoom * (1. + .15 * way * (age - .7)), mix(from, to, age / 1.4), .02 * way * (age - .7)), .9);
    }
    vec3 scene(vec2 uv, vec2 p) {
      float t = T / 13., k = floor(t), f = t - k;
      vec3 c = take(p, k, f);
      if (f < .4) c = mix(take(p, k - 1., f + 1.), c, smoothstep(0., .4, f));
      return c * (.8 + .28 * sin(p.x * 1.6 - T * .22 + S.w * 6.));
    }`,
    // One whole cover floating in front, with a breathing glow in its own colours
    float: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, h = .29 + .035 * sin(T * .19);
      vec2 o = vec2(w * .29 * sin(T * .085 + S.x * 6.28), .06 * sin(T * .24 + S.y * 6.));
      vec3 c = base(p) * .8;
      for (int i = 0; i < 3; i++) {
        float n = float(i), a = T * .2 + n * 2.094 + S.z * 6.;
        vec2 l = o + vec2(cos(a), sin(a)) * h * 1.15;
        c += (i == 0 ? C0 : i == 1 ? C2 : C3 * .7) * .55 * exp(-dot(p - l, p - l) * 9.) * (.75 + .35 * sin(T * .45 + n * 2.));
      }
      put(c, p, o, h, .055 * sin(T * .15 + S.w * 6.), 0., 1.05);
      return c;
    }`,
    // Whole covers near and far, rising at different speeds
    depth: `vec3 scene(vec2 uv, vec2 p) {
      vec3 c = base(p); float w = R.x / R.y;
      for (int i = 0; i < 8; i++) {
        float n = float(i), z = n / 7., h = mix(.065, .23, z * z), span = 1. + 2.9 * h;
        float life = T * mix(.016, .05, z) / span + fract(n * .382 + S.x), cyc = floor(life), f = life - cyc;
        float x = (fract(n * .618 + S.y + cyc * .27) - .5) * (w + .1) + .03 * sin(T * .13 + n * 2.);
        put(c, p, vec2(x, (f - .5) * span), h, .09 * sin(T * .1 + n * 1.9), 2.4 * abs(z - .75), mix(.5, 1., z));
      }
      return c;
    }`,
    // A record turning half out of its sleeve
    vinyl: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, h = .31, side = S.x < .5 ? -1. : 1.;
      vec2 o = vec2(-side * w * .17 + w * .09 * sin(T * .08 + S.y * 6.), .03 * sin(T * .17));
      vec2 q = p - o - vec2(side * h * (1.05 + .3 * sin(T * .12 + S.z * 6.)), 0.);
      vec3 c = base(p); float r = length(q), a = atan(q.y, q.x), rec = h * .95;
      c *= 1. - .6 * smoothstep(rec + .06, rec - .02, length(q + vec2(0., .02)));
      float groove = .5 + .5 * sin(r * 900.) * smoothstep(1100., 1500., R.y * 2.), song = smoothstep(.004, .0, abs(fract(r / rec * 5.) - .5) * rec * .2);
      float shine = pow(abs(cos(a - .8 - .25 * sin(T * .16))), 22.) + .55 * pow(abs(cos(a + .7 + .2 * sin(T * .13))), 40.);
      vec3 disc = vec3(.016) + (C3 * .8 + .2) * shine * (.62 + .25 * groove) * (1. - .5 * song) + .03 * groove;
      disc += C3 * .25 * smoothstep(.006, .0, abs(r - rec + .004));
      float turn = a - T * .7, label = smoothstep(.0015, -.0015, r - rec * .36);
      vec3 paper = mix(C0, C2, smoothstep(-.02, .02, sin(turn))) * (.75 + .25 * smoothstep(.002, .0, abs(r - rec * .27)));
      paper = mix(paper, C3, smoothstep(.0015, -.0015, length(q - vec2(cos(T * .7), sin(T * .7)) * rec * .2) - rec * .035));
      disc = mix(disc, paper * .8, label) * smoothstep(.004, .007, r);
      c = mix(c, disc, smoothstep(.0015, -.0015, r - rec));
      put(c, p, o, h, 0., 0., 1.);
      return c;
    }`,
    // A wall of covers under two wandering lamps
    wall: `vec3 scene(vec2 uv, vec2 p) {
      float h = .165, pitch = .372, a = S.x * 6.28, w = R.x / R.y;
      vec2 q = rot(.05 * sin(T * .05 + S.y * 6.)) * p * (1. + .1 * sin(T * .09)) + vec2(cos(a), sin(a) * .7) * T * .015 + S.zw * 20.;
      float row = floor(q.y / pitch); q.x += pitch * .5 * mod(row, 2.);
      vec2 id = vec2(floor(q.x / pitch), row), l = q - (id + .5) * pitch;
      float light = .3;
      for (int i = 0; i < 2; i++) {
        float n = float(i); vec2 d = p - vec2(w * .42 * sin(T * (.13 - n * .04) + n * 2.6 + S.z * 6.), .3 * cos(T * (.1 + n * .05) + n));
        light += 1.05 * exp(-dot(d, d) * 7.);
      }
      vec3 c = C1 * .16; float e = max(abs(l.x), abs(l.y)) - h;
      c = mix(c * smoothstep(-.005, .022, e), pic(.5 + l * .5 / h, .7) * (.85 + .2 * sin(T * .2 + h1(id) * 40.)), smoothstep(.0014, -.0014, e));
      return c * light;
    }`,
    // The cover hung in a gallery, with two swinging spotlights
    gallery: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y; vec2 s = p;
      p = p * (1. - .07 * sin(T * .11 + S.x * 6.)) + vec2(.05 * sin(T * .09 + S.y * 6.), .015 * sin(T * .13));
      vec3 c = mix(C1, C0, .4) * (.95 + .06 * noise(p * 60.));
      vec2 d = abs(p) - .385;
      float frame = smoothstep(.0015, -.0015, max(d.x, d.y)); vec2 sh = max(abs(p + vec2(0., .04)) - .37, 0.);
      c *= 1. - .75 * exp(-dot(sh, sh) / .004);
      c = mix(c, C3 * .55 + .1, frame);
      put(c, p, vec2(0.), .35, 0., 0., 1.);
      float light = .16;
      for (int i = 0; i < 2; i++) {
        float n = float(i) * 2. - 1.;
        vec2 v = s - vec2(n * w * .27, .72); float to = -n * .3 + .42 * sin(T * .17 + n * 1.3 + S.z * 6.);
        float off = abs(atan(v.x, -v.y) - to);
        light += .95 * smoothstep(.34, .12, off) * exp(-length(v) * .25);
        c += C3 * .035 * smoothstep(.34, .1, off) * exp(-length(v) * 1.2);
      }
      return c * light;
    }`,
    // Sunlight through a window, with the shadows of leaves, moving across the cover
    window: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, side = S.x < .5 ? -1. : 1.;
      vec2 q = vec2(p.x * side + p.y * .42 - w * .3 * sin(T * .1 + S.y * 6.), p.y - .07 * sin(T * .08)) / vec2(.46, .52);
      vec2 f = abs(fract(q) - .5), n = abs(q);
      float pane = smoothstep(.482, .445, max(f.x, f.y)) * smoothstep(1.52, 1.42, n.x) * smoothstep(1.52, 1.4, n.y);
      vec2 b = p + .025 * vec2(sin(T * .5 + p.y * 3.), cos(T * .4 + p.x * 3.));
      float leaf = smoothstep(.42, .56, fbm(rot(.6) * b * vec2(3.2, 6.) + vec2(T * .05, S.z * 30.)));
      float light = pane * mix(.22, 1., leaf);
      return pic(view(p), .9) * (.2 + 1.3 * light * vec3(1.06, 1., .88)) + C3 * light * .06;
    }`,
    // Shafts of light falling across the cover, with floating dust
    shafts: `vec3 scene(vec2 uv, vec2 p) {
      vec3 k = pic(view(p), .9);
      if (S.x < .5) p.x = -p.x;
      vec2 v = p - vec2(-.75 - S.y * .35, .85);
      float a = atan(v.y, v.x) + .14 * sin(T * .09 + S.w * 6.), d = length(v), t = T * .034;
      float ray = noise(vec2(a * 9. + t + S.z * 20., S.w * 9.)) * .6 + noise(vec2(a * 23. - t * 1.6, 4. + t)) * .4;
      ray = smoothstep(.36, .8, ray) * exp(-d * .35);
      vec3 c = k * (.2 + 1.5 * ray) + C3 * ray * .2;
      for (int i = 0; i < 2; i++) {
        float z = 6. + 6. * float(i);
        vec2 g = p * z + vec2(T * .09, -T * .06) * (1. + float(i)) + 7. * float(i), id = floor(g), h = h2(id + S.w * 20.);
        vec2 f = fract(g) - .5 - (h - .5) * .6;
        float r = .018 + .05 * h.x * h.x;
        c += C3 * smoothstep(r, r * .2, length(f)) * step(.5, h.y) * (.1 + ray) * .7;
      }
      return c;
    }`,
    // Out-of-focus lights in the colours of the cover, rising in front of it
    bokeh: `vec3 scene(vec2 uv, vec2 p) {
      vec3 c = pic(view(p), 1.2) * .5;
      float w = R.x / R.y;
      for (int i = 0; i < 20; i++) {
        float n = float(i);
        vec2 h = h2(vec2(n * 7.1 + S.x * 90., S.y * 70. + n)), g = h2(vec2(S.z * 50. + n, n * 3.3));
        float far = .35 + .65 * g.x, r = mix(.03, .15, g.x * g.x);
        float life = T * mix(.02, .036, g.y) + h.y, cyc = floor(life), f = life - cyc;
        vec2 o = h2(vec2(cyc * 3.1 + n, S.w * 60. + n));
        vec2 pos = vec2((o.x - .5) * (w + .3) + .09 * sin(T * .16 * far + n), o.y - .5 + (f - .5) * .75 * far);
        float d = length(p - pos), e = mix(.006, .03, abs(g.x - .45) * 1.8);
        float disc = 1. - smoothstep(r - e, r + e, d), rim = disc * smoothstep(r * .72, r, d);
        vec3 k = mix(i % 3 == 0 ? C0 : i % 3 == 1 ? C2 : C3, C3, .25);
        c += k * (disc * .3 + rim * .3) * smoothstep(0., .3, f) * smoothstep(1., .7, f) * mix(1.4, .7, g.x);
      }
      return c;
    }`,
    // Snow falling in front of the cover
    snow: `vec3 scene(vec2 uv, vec2 p) {
      vec3 c = pic(view(p), 1.) * (.62 + .2 * sin(p.x * 1.3 + T * .15));
      float wind = .16 * sin(T * .07 + S.x * 6.);
      for (int i = 0; i < 5; i++) {
        float n = float(i), z = n / 4., k = mix(10.5, 3., sqrt(z));
        vec2 g = (p + vec2(wind * (.4 + z) + .02 * n, T * mix(.028, .085, z))) * k + S.yz * 30. + n * 5.7, id = floor(g), h = h2(id + n * 17.);
        vec2 f = fract(g) - .5 - (h - .5) * .45 - vec2(.13 * sin(T * mix(.35, .6, h.y) + h.x * 40.), 0.);
        float r = mix(.07, .13, h.x), soft = mix(.35, .1, z);
        c += (C3 * .4 + .6) * smoothstep(r, r * soft, length(f)) * step(.35, h.y) * mix(.4, .62, h.x) * mix(1., .6, z);
      }
      return c;
    }`,
    // Instant photos of the cover on a table, passing under a patch of sunlight
    photos: `vec3 scene(vec2 uv, vec2 p) {
      float a = S.x * 6.28, cell = .52; vec2 s = p;
      p = rot(.2 + .04 * sin(T * .05)) * p * (1. + .07 * sin(T * .08 + S.y * 6.)) + vec2(cos(a), sin(a) * .6) * T * .016 + S.zw * 20.;
      vec2 id = floor(p / cell), h = h2(id + 3.), q = p - (id + .5) * cell - (h - .5) * .03;
      float turn = (h.x - .5) * .34 + .025 * sin(T * .2 + h.y * 40.);
      vec3 c = mix(C1, C0, .25) * (.3 + .05 * noise(p * vec2(6., 70.)));
      vec2 r = rot(turn) * q, d = abs(r + vec2(0., .022)) - vec2(.187, .213);
      vec2 sh = max(abs(rot(turn) * (q + vec2(-.012, .02)) + vec2(0., .022)) - vec2(.175, .2), 0.);
      c *= 1. - .7 * exp(-dot(sh, sh) / .0012);
      c = mix(c, vec3(.8, .78, .74), smoothstep(.0014, -.0014, max(d.x, d.y)));
      float e = max(abs(r.x), abs(r.y)) - .165;
      c = mix(c, pic(.5 + r * .5 / .165, .6), smoothstep(.0014, -.0014, e));
      float x = s.x + s.y * .5 - R.x / R.y * .45 * sin(T * .1 + S.w * 6.);
      return c * (.3 + 1.05 * exp(-x * x * 5.));
    }`,
    // The cover among stars that wheel slowly round it
    stars: `vec3 scene(vec2 uv, vec2 p) {
      vec2 o = vec2(R.x / R.y * .22 * sin(T * .05 + S.x * 6.), .03 * sin(T * .15));
      vec2 q = p - o;
      float cloud = fbm(rot(T * .012) * q * 1.9 + S.zw * 20.);
      vec3 c = C1 * .1 + mix(C0, C2, smoothstep(.35, .65, cloud)) * .5 * smoothstep(.38, .8, cloud);
      for (int i = 0; i < 3; i++) {
        float n = float(i), k = 22. - n * 6.;
        vec2 g = rot(T * (.012 + .008 * n) + n) * q * k + S.yz * 30. + n * 9., id = floor(g), h = h2(id + n * 31.);
        float d = length(fract(g) - .5 - (h - .5) * .6), tw = .65 + .35 * sin(T * mix(.4, .9, h.y) + h.x * 40.);
        c += mix(C3, vec3(1.), .5) * tw * step(.45, h.x) * (smoothstep(.07, .015, d) + .25 * exp(-d * 11.)) * (.4 + .3 * n);
      }
      c += mix(C0, C3, .4) * .3 * exp(-dot(q, q) * 5.) * (.8 + .3 * sin(T * .35));
      put(c, p, o, .25 + .02 * sin(T * .14), .04 * sin(T * .11), 0., 1.);
      return c;
    }`,
    // Strips of film with the cover in every frame, running past each other
    film: `void strip(inout vec3 c, vec2 q, float h, float blur, float light) {
      float edge = abs(q.y) - h * 1.36, soft = .0014 + .006 * blur, cell = h * 2.2;
      c *= 1. - .6 * exp(-max(edge, 0.) * 26.);
      float x = fract(q.x / (h * .37)) - .5; vec2 k = abs(vec2(x * h * .37, abs(q.y) - h * 1.19)) - vec2(h * .085, h * .065);
      vec3 f = mix(vec3(.02), c * 1.5 + C3 * .1, smoothstep(soft, -soft, max(k.x, k.y)));
      vec2 l = vec2((fract(q.x / cell) - .5) * cell, q.y);
      f = mix(f, pic(.5 + l * .5 / h, .3 + blur) * light, smoothstep(soft, -soft, max(abs(l.x), abs(l.y)) - h));
      c = mix(c, f, smoothstep(soft, -soft, edge));
    }
    vec3 scene(vec2 uv, vec2 p) {
      vec3 c = base(p) * 1.1; float way = S.x < .5 ? -1. : 1.;
      strip(c, rot(-.16 * way) * (p - vec2(0., .26)) + vec2(way * T * .018 + S.y * 9., 0.), .13, 1.4, .5);
      strip(c, rot(.09 * way + .015 * sin(T * .1)) * (p + vec2(0., .06 + .02 * sin(T * .13))) - vec2(way * T * .024 + S.z * 9., 0.), .25, 0., 1.);
      float x = p.x - R.x / R.y * .4 * sin(T * .12 + S.w * 6.);
      return c * (.5 + .7 * exp(-x * x * 3.));
    }`,
    // The cover in the glow of a fire, with sparks rising
    embers: `vec3 scene(vec2 uv, vec2 p) {
      float glow = .8 + .22 * (noise(vec2(T * .22, S.x * 40.)) - .5) + .1 * sin(T * .3);
      float fire = exp(-(p.y + .5) * 1.7) * (.7 + .5 * noise(vec2(p.x * 2.2 + T * .12, T * .13)));
      vec3 warm = mix(vec3(1., .5, .2), C3, .3);
      vec3 c = pic(view(p), .9) * (.22 + 1.15 * fire * glow) * mix(vec3(1.), vec3(1.15, .95, .75), .8) + warm * fire * glow * .1;
      for (int i = 0; i < 4; i++) {
        float n = float(i), z = n / 3., k = mix(11., 4.5, z);
        vec2 g = (p - vec2(.05 * sin(T * .2 + p.y * 3. + n * 2.), T * mix(.03, .075, z))) * k + S.yz * 30. + n * 7.3, id = floor(g), h = h2(id + n * 13.);
        float d = length(fract(g) - .5 - (h - .5) * .5 - .1 * vec2(sin(T * .5 + h.x * 40.), 0.));
        float live = smoothstep(.45, -.35, p.y + (h.y - .5) * .5) * (.7 + .3 * sin(T * mix(.7, 1.2, h.x) + h.y * 40.));
        c += warm * step(.55, h.x) * live * (1.3 * smoothstep(.055, .015, d) + .35 * exp(-d * 13.));
      }
      return c;
    }`,
    // Mist drifting in front of the cover, thinning and closing again
    mist: `vec3 scene(vec2 uv, vec2 p) {
      float way = S.x < .5 ? -1. : 1.;
      vec2 a = p * vec2(1.7, 3.) + vec2(way * T * .045, T * .008) + S.yz * 30., b = p * vec2(3., 5.) + vec2(way * T * .085, -T * .012) + S.wz * 30.;
      float m = .62 * fbm(a) + .38 * fbm(b), open = .06 * sin(T * .13 + S.w * 6.) + .1 * p.y;
      m = .72 * smoothstep(.4 + open, .64 + open, m);
      vec3 k = pic(view(p), .9);
      return k * (.8 - .68 * m) * (1. - .35 * m) + mix(C3, vec3(.85), .45) * m * .85;
    }`,
    // Neon frames in the cover's colours, spreading out from the whole cover
    neon: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, h = .235 + .015 * sin(T * .2);
      vec2 o = vec2(w * .2 * sin(T * .06 + S.x * 6.), .035 * sin(T * .16));
      vec3 c = base(p) * .45;
      float d = length(max(abs(p - o) - h, 0.)), x = d * 6.5 - T * .115, id = floor(x), f = abs(fract(x) - .5) / 6.5;
      float pick = mod(id, 3.), fade = smoothstep(.0, .1, d) * exp(-d * 1.5);
      vec3 col = pick < .5 ? C0 : pick < 1.5 ? C2 : C3;
      c += (col * 1.5 * smoothstep(.0045, .0015, f) + col * .75 * exp(-f * 52.)) * fade;
      put(c, p, o, h, 0., 0., 1.05);
      return c;
    }`,
    // Northern lights in the cover's colours above the cover
    aurora: `vec3 scene(vec2 uv, vec2 p) {
      vec3 c = pic(view(p), .9) * .36;
      float side = S.x < .5 ? -1. : 1.;
      for (int i = 0; i < 3; i++) {
        float n = float(i), sd = S.y * 40. + n * 13.7;
        float x = p.x * side + .17 * sin(p.y * 2.5 + T * .14 + n);
        float d = p.y + .3 - n * .2 - .6 * (noise(vec2(x * 1.1 + sd, T * .07 + n)) - .5) - x * .12;
        float body = smoothstep(-.02, .08, d) * exp(-max(d, 0.) * (3.2 - n * .4));
        float ray = mix(noise(vec2(x * 17. + sd + T * .1, T * .16)), noise(vec2(x * 5. - sd - T * .08, T * .13)), .5);
        c += (i == 0 ? C0 : i == 1 ? C2 : C3) * body * (.08 + 1.5 * ray * ray);
      }
      return c;
    }`,
    // Petals in the cover's colours, turning as they fall
    petals: `float r0(float h) { return .075 + .035 * h; }
    vec3 scene(vec2 uv, vec2 p) {
      vec3 c = pic(view(p), 1.) * (.68 + .2 * sin(p.x * 1.2 - T * .16));
      float way = S.x < .5 ? -1. : 1.;
      for (int i = 0; i < 4; i++) {
        float n = float(i), z = n / 3., k = mix(5.4, 2.1, z);
        vec2 g = (p + vec2(-way * T * mix(.018, .045, z), T * mix(.03, .07, z))) * k + S.yz * 30. + n * 5.7, id = floor(g), h = h2(id + n * 17.);
        vec2 f = fract(g) - .5 - (h - .5) * .35 - .1 * vec2(sin(T * .45 + h.x * 40.), 0.);
        f = rot(T * mix(-.35, .35, h.y) + h.x * 40.) * f;
        f.y /= .55 + .4 * abs(sin(T * .3 + h.y * 40.));
        f.x += r0(h.y) * .35; float r = r0(h.y) * (1. - .45 * smoothstep(0., 1.6, f.x / r0(h.y))), body = length(vec2(f.x + 1.6 * f.y * f.y, f.y)), soft = mix(.03, .012, z) + .02 * step(.9, z);
        float m = smoothstep(r + soft, r - soft, body) * step(.5, h.x);
        vec3 col = mix(vec3(1., .56, .64), C3, .25) * (.82 + .18 * smoothstep(-r, r * .6, f.x));
        c = mix(c * (1. - .2 * step(.5, h.x) * smoothstep(r * 1.7, r, body)), col * mix(.6, .95, z), m * .88);
      }
      return c;
    }`,
    // The cover in the dark, lit by fireflies
    fireflies: `vec3 scene(vec2 uv, vec2 p) {
      vec3 k = pic(view(p), .9), c = k * .16, warm = mix(vec3(.95, .9, .45), C3, .35); float w = R.x / R.y;
      for (int i = 0; i < 11; i++) {
        float n = float(i); vec2 h = h2(vec2(n * 5.3 + S.x * 60., S.y * 60. + n)), g = h2(vec2(S.z * 60. + n, n * 2.7));
        vec2 o = vec2((fract(n * .618 + S.w) - .5) * w, (h.y - .5) * .85);
        o += vec2(.2 * sin(T * mix(.1, .19, h.x) + g.x * 6.28), .13 * sin(T * mix(.13, .23, g.y) + h.y * 6.28)) + .02 * vec2(sin(T * .6 + n), cos(T * .5 + n));
        float d = length(p - o), on = smoothstep(-.5, .7, sin(T * mix(.3, .5, g.x) + n * 2.4));
        c += k * warm * on * 1.15 * exp(-d * d * 22.) + warm * on * (1.1 * smoothstep(.009, .003, d) + .3 * exp(-d * 34.));
      }
      return c;
    }`,
    // The whole cover inside the whole cover, coming closer without end
    endless: `vec3 scene(vec2 uv, vec2 p) {
      float t = T * .04, f = fract(t), k = floor(t);
      vec2 o = vec2(R.x / R.y * .1 * sin(T * .05 + S.x * 6.), .04 * sin(T * .07 + S.y * 6.));
      vec3 c = vec3(0.);
      for (int i = 5; i >= 0; i--) {
        float n = float(i), h = .05 * pow(2.3, n + f); vec3 behind = c;
        put(c, p, o, h, .05 * sin((k - n) * 2.4 + S.z * 6.) + .02 * sin(T * .1), 0., mix(1., .55, smoothstep(.35, 1.6, h)));
        if (i == 0) c = mix(behind, c, smoothstep(0., .6, f));
      }
      float x = p.x + p.y * .4 - R.x / R.y * .6 * sin(T * .11 + S.w * 6.);
      return c * (.72 + .45 * exp(-x * x * 6.));
    }`,
    // Whole covers going round on a merry-go-round
    carousel: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, x = T * .08 + S.x * 8., f = x - floor(x + .5), s = f > 0. ? -1. : 1.;
      vec3 c = base(p) * .7;
      vec2 g = (p + vec2(0., .23)) / vec2(w * .4, .13);
      c += mix(C0, C3, .4) * .22 * exp(-dot(g, g) * 1.1);
      // From the farthest to the nearest
      for (int i = 0; i < 8; i++) {
        float n = float(i), k = (i % 2 == 1 ? s * (n + 1.) : -s * n) * .5, a = (k + f) * .7854, z = .5 - .5 * cos(a);
        vec2 o = vec2(sin(a) * w * .37, mix(.17, -.05, z) + .012 * sin(T * .3 + n));
        put(c, p, o, mix(.075, .27, z * z), 0., 1.6 * (1. - z), mix(.3, 1.05, z));
      }
      return c;
    }`,
    // The cover as a moon: a wandering light takes it through its phases, a small one circles it
    moon: `void ball(inout vec3 c, vec2 q, float r, vec3 sun, float blur) {
      float d = length(q); vec3 n = vec3(q / r, sqrt(max(1. - d * d / (r * r), 0.)));
      float lit = smoothstep(-.12, .55, dot(n, sun));
      c += C3 * .55 * exp(-max(d - r, 0.) * 15. / (r * 3.)) * smoothstep(-.7, 1., dot(q / max(d, 1e-4), sun.xy)) * step(r, d);
      c = mix(c, pic(.5 + q * .5 / r, blur) * (.1 + 1.1 * lit), smoothstep(.0015, -.0015, d - r));
    }
    vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, a = 1.35 * sin(T * .15 + S.x * 6.), b = T * .16 + S.y * 6.;
      vec2 o = vec2(w * .12 * sin(T * .06 + S.z * 6.), .02 * sin(T * .17));
      vec3 sun = normalize(vec3(sin(a), .3, cos(a))), c = base(p) * .55;
      vec2 m = o + rot(.3) * vec2(cos(b) * w * .36, sin(b) * .13), e = rot(-.3) * (p - o) / vec2(w * .36, .13);
      float path = abs(length(e) - 1.) * .13;
      vec3 track = C3 * .16 * smoothstep(.004, .0, path);
      c += track;
      if (sin(b) > 0.) ball(c, p - m, .075, sun, 1.2);
      ball(c, p - o, .37, sun, 0.);
      if (e.y < 0.) c += track;
      if (sin(b) <= 0.) ball(c, p - m, .095, sun, 1.);
      return c;
    }`,
    // A hand of covers that opens and closes like a fan
    fan: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, open = .165 + .105 * sin(T * .17 + S.x * 6.), sway = .1 * sin(T * .11 + S.y * 6.);
      vec2 pivot = vec2(w * .06 * sin(T * .07 + S.z * 6.), -.92);
      vec3 c = base(p);
      for (int i = 0; i < 7; i++) {
        float n = float(i), a = (3. - n) * open + sway, near = n / 6.;
        put(c, p, pivot + .87 * vec2(-sin(a), cos(a)), .235, a, 0., .62 + .42 * near + .16 * sin(T * .3 - n * .8));
      }
      return c;
    }`,
    // Covers hanging on threads, swinging gently past each other
    mobile: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y;
      vec3 c = base(p) * (.75 + .3 * uv.y);
      for (int i = 0; i < 7; i++) {
        float n = float(i), z = n / 6., h = mix(.075, .205, z), len = mix(.42, .74, fract(n * .618 + S.x));
        float a = mix(.1, .16, fract(n * .37 + S.y)) * sin(T * mix(.5, .36, z) + n * 2.1) + .05 * sin(T * .13 + S.z * 6.);
        vec2 pin = vec2((fract(n * .4286 + .08) - .46) * w * .95 + .05 * z * sin(T * .09 + S.w * 6.), .66);
        vec2 q = rot(a) * (p - pin);
        float light = mix(.45, 1.05, z), soft = mix(.003, .0012, z);
        c = mix(c, (C3 * .6 + .15) * light, smoothstep(soft, 0., abs(q.x) - .0006) * step(-len, q.y));
        put(c, p, pin + vec2(sin(a), -cos(a)) * (len + h), h, a, 1.6 * (1. - z), light);
        c = mix(c, C3 * light, smoothstep(.0015, -.0015, length(q + vec2(0., len + .012)) - .006));
      }
      return c;
    }`,
    // Hot-air balloons, each carrying the whole cover, drifting over the clouds
    balloons: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, way = S.x < .5 ? -1. : 1.;
      vec3 c = base(p) * mix(1.5, .8, uv.y);
      for (int i = 0; i < 5; i++) {
        float n = float(i), z = n / 4., h = mix(.05, .155, z), span = w + 4. * h, light = mix(.45, 1., z), soft = mix(.0035, .0014, z);
        float x = (fract(way * T * mix(.006, .0155, z) + n * .382 + S.y) - .5) * span;
        float y = mix(.05, -.17, z) + (fract(n * .618 + S.z) - .5) * mix(.35, .1, z) + .035 * sin(T * mix(.24, .17, z) + n * 2.);
        float tilt = .05 * sin(T * .25 + n * 1.7);
        vec2 o = vec2(x, y), q = rot(tilt) * (p - o), b = q - vec2(0., h * 2.75);
        float r = h * 1.35, low = clamp(-b.y / (r * 1.45), 0., 1.), half_ = b.y > 0. ? sqrt(max(r * r - b.y * b.y, 0.)) : r * mix(1., .26, low * low * (1.6 - .6 * low));
        float in_ = smoothstep(soft, -soft, abs(b.x) - half_) * smoothstep(soft, -soft, -b.y - r * 1.45);
        float cord = smoothstep(soft, 0., abs(abs(q.x) - mix(h * .9, r * .26, clamp((q.y - h) / (h * .8), 0., 1.))) - .0005) * step(h, q.y) * step(-r * 1.45, -b.y + .0);
        cord *= step(b.y, -r * 1.4);
        c = mix(c, (C3 * .6 + .1) * light, cord);
        float g = asin(clamp(b.x / max(half_, 1e-4), -1., 1.)) / 3.1416 * 6. + .5, k = mod(floor(g), 3.);
        vec3 silk = k < .5 ? C0 : k < 1.5 ? C3 * .85 : C2;
        silk *= (.5 + .6 * smoothstep(-1.2, .9, (b.y - b.x * .6) / r)) * (.8 + .2 * smoothstep(0., .12, .5 - abs(fract(g) - .5)));
        c = mix(c, silk * light * .8, in_);
        put(c, p, o, h, tilt, 1.4 * (1. - z), light);
        float m = fbm(p * vec2(1.6, 3.6) + vec2(-way * T * mix(.012, .035, z) + n * 5., n * 3.));
        c = mix(c, mix(C1, C3, .35) * mix(.4, .62, z), .6 * smoothstep(.42, .75, m + .35 * (-.22 - p.y)) * smoothstep(.12, -.3, p.y));
      }
      return c;
    }`,
    // A Ferris wheel at night with a whole cover in every cabin
    ferris: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, way = S.x < .5 ? -1. : 1., r = .74, h = .135, turn = way * T * .05 + S.y * 6.;
      vec2 hub = vec2(w * .05 * sin(T * .06 + S.z * 6.), -.47), q = p - hub; float d = length(q), a = atan(q.y, q.x) - turn;
      vec3 c = base(p) * mix(1.3, .7, uv.y);
      c += C0 * .3 * exp(-d * d * 3.);
      float spoke = abs(fract(a / 6.2832 * 12. + .5) - .5) * 6.2832 / 12. * d;
      vec3 steel = mix(C1, C3, .3) * .7;
      c = mix(c, steel, .8 * smoothstep(.0035, .0015, spoke) * step(d, r));
      c = mix(c, steel * 1.2, smoothstep(.0045, .0025, min(abs(d - r), abs(d - r * .62))));
      // Small lamps along the two rims, with a slow wave of light
      for (int i = 0; i < 2; i++) {
        float rr = i == 0 ? r : r * .62, num = i == 0 ? 72. : 48., x = a / 6.2832 * num, k = floor(x);
        float l = length(vec2((fract(x) - .5) / num * 6.2832 * rr, d - rr)), on = .55 + .45 * sin(k / num * 6.2832 * 3. - T * .5);
        c += mix(C3, i == 0 ? C2 : C0, .35) * on * (1.2 * smoothstep(.007, .003, l) + .3 * exp(-l * 60.));
      }
      for (int i = 0; i < 12; i++) {
        float n = float(i), b = turn + n * .5236, swing = .06 * sin(T * .4 + n * 1.9);
        vec2 pin = hub + r * vec2(cos(b), sin(b)), v = rot(swing) * (p - pin);
        if (pin.y < -.6) continue;
        float rope = abs(abs(v.x) + v.y * 1.6) * .53;
        c = mix(c, C3 * .6, smoothstep(.0025, .001, rope) * step(-.055, v.y) * step(v.y, 0.));
        put(c, p, pin + vec2(sin(swing), -cos(swing)) * (h + .05), h, swing, 0., 1.);
        c = mix(c, C3 * .9, smoothstep(.0015, -.0015, length(v) - .009));
      }
      return c;
    }`,
    // The cover afloat on a night sea, rocking between the waves
    sea: `float wave(float x, float n) {
      float d = n * 1.7 + S.x * 20., v = mod(n, 2.) * 2. - 1.;
      return .034 * sin(x * 2.6 + v * T * .3 + d) + .016 * sin(x * 5.3 - v * T * .38 + d * 2.) + .006 * sin(x * 11. + v * T * .55 + d);
    }
    vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y; vec3 c = base(p) * mix(.6, 1.25, uv.y);
      vec2 o = vec2(w * .2 * sin(T * .07 + S.y * 6.), 0.); float lift = wave(o.x, 2.);
      vec2 l = p - vec2(o.x, .02);
      c += C3 * .28 * exp(-dot(l, l) * 7.);
      for (int i = 0; i < 6; i++) {
        float n = float(i), z = n / 5.;
        if (i == 2) put(c, p, vec2(o.x, .02 + lift * 1.3), .27, .09 * sin(T * .33 + S.z * 6.) + .03 * sin(T * .21), 0., 1.05);
        float d = mix(-.07, -.4, z) + wave(p.x * mix(1.5, .8, z), n) * mix(.6, 1.35, z) - p.y;
        vec3 water = mix(C0, C1, z) * mix(.62, .32, z) * (1. - .5 * smoothstep(0., .2, d));
        water += C3 * (.5 * exp(-max(d, 0.) * 130.) + .16 * exp(-max(d, 0.) * 22.)) * (.55 + .45 * exp(-pow(p.x - o.x, 2.) * 5.));
        c = mix(c, water, smoothstep(-.0015, .0015, d) * .94);
      }
      return c;
    }`,
    // The cover on lit billboards above a city passing by at night
    city: `void block(inout vec3 c, vec2 p, float n, float cell, float top, vec3 wall, float win) {
      float id = floor(p.x / cell); vec2 h = h2(vec2(id, n * 9. + S.z * 40.));
      float x = (fract(p.x / cell) - .5) * cell, half_ = cell * mix(.38, .5, h.x), roof = top + (h.y - .5) * .2;
      float m = smoothstep(.0012, -.0012, max(abs(x) - half_, p.y - roof));
      vec2 g = vec2(x, p.y - roof) / win, k = floor(g), f = abs(fract(g) - .5); vec2 r = h2(k + id * 13. + n * 7.);
      float on = step(.52, r.x) * smoothstep(-.3, .3, sin(T * mix(.1, .3, r.y) + r.x * 60.)) * step(k.y, -1.5) * step(abs(x), half_ - win);
      vec3 lamp = mix(mix(C3, vec3(1., .8, .5), .5), C2, step(.8, r.y)) * on * smoothstep(.33, .27, f.x) * smoothstep(.36, .3, f.y);
      c = mix(c, wall + lamp * mix(.35, .7, n / 2.), m);
    }
    vec3 scene(vec2 uv, vec2 p) {
      float way = S.x < .5 ? -1. : 1., go = way * T * .028 + S.y * 50., cell = 1.12, h = .215;
      vec3 c = base(p) * mix(1.5, .7, uv.y);
      block(c, p + vec2(go * .3, 0.), 0., .13, -.03, C1 * .3, .016);
      block(c, p + vec2(go * .6, 0.), 1., .2, -.13, C1 * .2, .021);
      float x = p.x + go, id = floor(x / cell); vec2 q = vec2(x - (id + .5) * cell, p.y);
      vec2 o = vec2(0., .1 + .06 * (h1(vec2(id, 5.)) - .5)), d = abs(q - o), post = abs(vec2(abs(q.x) - h * .6, q.y + .3)) - vec2(.008, .3);
      float pulse = .85 + .15 * sin(T * .5 + id * 2.);
      c += mix(C0, C3, .5) * .5 * pulse * exp(-length(max(d - h, 0.)) * 9.);
      c = mix(c, vec3(.03), smoothstep(.0012, -.0012, max(post.x, post.y)));
      put(c, q, o, h, 0., 0., 1.1);
      float e = max(d.x, d.y) - h - .012, bulb = abs(e);
      c = mix(c, vec3(.04), smoothstep(.0012, -.0012, e) * smoothstep(-.013, -.011, e));
      c += C3 * pulse * (smoothstep(.003, .0008, bulb) + .4 * exp(-bulb * 90.));
      block(c, p + vec2(go * 1.35 + 3., 0.), 2., .31, -.31, vec3(.02) + C1 * .08, .03);
      return c;
    }`,
    // Slow fireworks in the cover's colours opening behind the whole cover
    fireworks: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y; vec3 c = base(p) * .55;
      vec2 o = vec2(w * .1 * sin(T * .07 + S.x * 6.), -.03 + .02 * sin(T * .16));
      for (int i = 0; i < 6; i++) {
        float n = float(i), life = T * .085 + n / 6. + S.y, cyc = floor(life), f = life - cyc;
        vec2 h = h2(vec2(n * 7.3 + cyc * 3.1, S.z * 60. + cyc)), g = h2(vec2(cyc + S.w * 40., n * 5.1));
        float side = mod(n, 2.) * 2. - 1., size = mix(.26, .42, g.x), grow = 1. - exp(-f * 4.5);
        vec2 q = p - vec2(side * w * mix(.17, .43, h.x), mix(-.02, .36, h.y)) + vec2(0., .13 * f * f);
        float d = length(q), show = smoothstep(0., .1, f) * smoothstep(1., .45, f);
        vec3 col = mix(i % 3 == 0 ? C0 : i % 3 == 1 ? C2 : C3, C3, .3);
        c += col * .3 * show * exp(-d * d / (size * size) * 3.);
        for (int j = 0; j < 3; j++) {
          float m = float(j), num = 30. - 8. * m, x = atan(q.y, q.x) / 6.2832 * num + m * .37 + g.y * 9., k = mod(floor(x), num);
          float far = size * grow * (1. - .3 * m) * (.86 + .14 * h1(vec2(k, n + cyc))), across = (fract(x) - .5) / num * 6.2832 * d;
          float back = far - d, tail = smoothstep(-.002, .002, back) * exp(-max(back, 0.) * mix(16., 30., f));
          float l = length(vec2(across, back)), tw = .75 + .25 * sin(T * .9 + k * 2.4);
          c += col * show * tw * (.75 * tail * smoothstep(.0035, .0008, abs(across)) + 1.5 * smoothstep(.0075, .002, l) + .3 * exp(-l * 70.));
        }
      }
      put(c, p, o, .285 + .012 * sin(T * .2), .03 * sin(T * .13 + S.w * 6.), 0., 1.05);
      return c;
    }`,
    // Silk ribbons in the cover's colours waving behind the whole cover
    ribbons: `vec3 scene(vec2 uv, vec2 p) {
      float w = R.x / R.y, way = S.x < .5 ? -1. : 1.; vec3 c = base(p) * .6;
      for (int i = 0; i < 6; i++) {
        float n = float(i), z = n / 5., x = p.x * way, s = S.y * 30. + n * 2.3, t = T * mix(.16, .26, z);
        float a = x * mix(2.1, 1.5, z) - t + s, b = x * 3.7 - t * 1.5 + s * 1.7;
        float y = (z - .5) * .62 + .15 * sin(a) + .05 * sin(b), slope = .15 * mix(2.1, 1.5, z) * cos(a) + .185 * cos(b);
        // The ribbon turns about its own length: it narrows, then shows its other side
        float twist = sin(x * 1.9 - t * .8 + s * 1.3), wide = mix(.018, .085, abs(twist));
        float d = (p.y - y) / sqrt(1. + slope * slope), e = d / wide;
        vec3 col = i % 3 == 0 ? C0 : i % 3 == 1 ? C2 : mix(C1, C3, .45);
        float sheen = pow(.5 + .5 * cos(e * 2.2 - twist * 2.4), 4.), thread = .95 + .05 * sin(e * 60.);
        vec3 silk = col * (.3 + .35 * smoothstep(-1., 1., twist)) * thread + mix(col, C3, .6) * sheen * .75;
        c *= 1. - .5 * exp(-pow(max(abs(d + .018) - wide * .8, 0.) * 26., 2.));
        c = mix(c, silk * mix(.6, 1., z), smoothstep(.0016, -.0016, abs(d) - wide));
      }
      vec2 o = vec2(w * .13 * sin(T * .075 + S.z * 6.), .03 * sin(T * .19));
      put(c, p, o, .29, .045 * sin(T * .15 + S.w * 6.), 0., 1.05);
      return c;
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
  let giveUpWhenSlow = false;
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
      // One pixel is the cover server's placeholder
      if (image && image.naturalWidth > 1) {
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
    slowFrames = gap > 60 && gap < (giveUpWhenSlow ? 2000 : 500) ? slowFrames + 1 : Math.max(0, slowFrames - 0.5);
    if (slowFrames > 40 && quality > 0.4) { quality *= 0.7; slowFrames = 0; sizeDirty = true; }
    else if (slowFrames > 40 && giveUpWhenSlow) {
      // Too weak even for the smallest picture: back to the still cover, as when the context is lost
      const lose = gl.getExtension('WEBGL_lose_context');
      if (lose) { lose.loseContext(); return; }
    }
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
    // giveUpWhenSlow: for the web display page, which also runs on weak televisions
    configure(onImage, options = {}) {
      onImageNeeded = onImage;
      giveUpWhenSlow = !!options.giveUpWhenSlow;
    },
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
