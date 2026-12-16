import { createCanvas, loadImage, Path2D, GlobalFonts } from '@napi-rs/canvas';
import { readFileSync as read } from 'node:fs';
import { fileURLToPath } from 'node:url';
const local = (path) => fileURLToPath(new URL(path, import.meta.url));
const root = local('../../website/img/');

for (const [font, weights] of [
  ['instrument-serif', ['400-normal', '400-italic']],
  ['hanken-grotesk', ['400-normal', '500-normal', '600-normal', '700-normal', '800-normal']],
  ['ibm-plex-mono', ['500-normal']],
]) {
  for (const wt of weights) {
    const filename = local(`node_modules/@fontsource/${font}/files/${font}-latin-${wt}.woff2`);
    if (!GlobalFonts.registerFromPath(filename, font + wt)) throw new Error('Could not load ' + filename);
  }
}

const W = 1600,
  H = 900,
  PI = Math.PI,
  TAU = 2 * PI;
const ink = '#0b2442',
  blue = '#144ecc',
  sky = '#78bcff',
  paper = '#fff4d9',
  butter = '#ffde60',
  coral = '#ff7755',
  navy = '#081a34';
const clamp = (a) => Math.max(0, Math.min(a, 1)),
  mix = (a, b, n) => a + (b - a) * n,
  slide = (t) => t * t * (3 - 2 * t),
  out = (t) => 1 - (1 - t) ** 4,
  cubic = (t) => (t < 0.5 ? 4 * t ** 3 : 1 - 4 * (1 - t) ** 3);
const progress = (t, start, len = 0.6, fn = slide) => fn(clamp((t - start) / len)),
  beat = (t, inAt, outAt, d = 0.35) => progress(t, inAt, d) * (1 - progress(t, outAt, d)),
  bell = (t, m, s) => Math.exp(-((t - m) ** 2) / (s * s)),
  pop = (t) => 1 + (t - 1) ** 2 * (2.22 * (t - 1) + 1.22);
export const canvas = createCanvas(W, H);
let ctx = canvas.getContext('2d');

function config() {
  ctx.imageSmoothingQuality = 'high';
  ctx.lineCap = 'round';
  ctx.lineJoin = 'round';
}
config();

function group(fn) {
  ctx.save();
  fn();
  ctx.restore();
}

function at(x, y, s, fn, ang = 0, sy = s) {
  group(() => {
    ctx.translate(x, y);
    if (ang) ctx.rotate(ang);
    ctx.scale(s, sy);
    fn();
  });
}

function alpha(a, fn) {
  if (a > 0.0001)
    group(() => {
      ctx.globalAlpha *= clamp(a);
      fn();
    });
}

function rect(x, y, w, h, r = 0) {
  ctx.beginPath();
  if (r) ctx.roundRect(x, y, w, h, r);
  else ctx.rect(x, y, w, h);
}

function box(x, y, w, h, col, r = 0, stroke = 0) {
  if (w < 0.01 || h < 0.01) return;
  rect(x, y, w, h, r);
  paint(col, stroke);
}

function ring(x, y, r, col, l = 0) {
  if (r <= 0.001) return;
  ctx.beginPath();
  ctx.arc(x, y, r, 0, TAU);
  paint(col, l);
}

function paint(col, line) {
  if (line) {
    ctx.strokeStyle = col;
    ctx.lineWidth = line;
    ctx.stroke();
  } else {
    ctx.fillStyle = col;
    ctx.fill();
  }
}

function clip(x, y, w, h, fn, r = 0) {
  if (w > 0.001 && h > 0.001)
    group(() => {
      rect(x, y, w, h, r);
      ctx.clip();
      fn();
    });
}

function path(d, col, width = 0, f = 1, offset = 0) {
  if (f < 0.001) return;
  let p = typeof d === 'string' ? new Path2D(d) : d;
  if (f < 0.999 || offset) p = new Path2D(p).trim(offset, Math.min(1, offset + f), false);
  if (width) {
    ctx.strokeStyle = col;
    ctx.lineWidth = width;
    ctx.stroke(p);
  } else {
    ctx.fillStyle = col;
    ctx.fill(p);
  }
}

function line(x, y, x1, y1, col, l = 2) {
  ctx.beginPath();
  ctx.moveTo(x, y);
  ctx.lineTo(x1, y1);
  paint(col, l);
}

function shadow(x, y, w, h, r = 20, dy = 22, blur = 40, col = '#040d223f', fill = paper) {
  group(() => {
    ctx.shadowColor = col;
    ctx.shadowOffsetY = dy;
    ctx.shadowBlur = blur;
    box(x + 1, y + 1, w - 2, h - 2, fill, r);
  });
}

// Named styles use the serif and monospace faces. Numeric weights use Hanken.
function font(size, style, spacing) {
  const [prefix, family, tracking] = faces[style] ?? [style + ' ', 'hanken-grotesk' + style + '-normal', -0.023];
  ctx.font = prefix + size + 'px "' + family + '"';
  ctx.letterSpacing = (spacing ?? tracking) * size + 'px';
}

const faces = {
  r: ['', 'instrument-serif400-normal', -0.027],
  i: ['italic ', 'instrument-serif400-italic', -0.027],
  m: ['500 ', 'ibm-plex-mono500-normal', 0],
};

function tw(str, size = 80, style = 'r', spacing) {
  font(size, style, spacing);
  return ctx.measureText(str).width;
}

function txt(str, x, y, size = 80, col = ink, style = 'r', align = 'left', spacing) {
  font(size, style, spacing);
  ctx.textAlign = align;
  ctx.fillStyle = col;
  ctx.fillText(str, x, y);
}

function typeLine(a, b, x, y, size, col, accent, align = 'center') {
  const w = tw(a, size, 'r') + size * 0.048,
    v = tw(b, size, 'i'),
    l = x - (align === 'left' ? 0 : (w + v) * 0.5);
  txt(a, l, y, size, col);
  txt(b, l + w, y, size, accent, 'i');
}

function rise(t, start, x, y, size, fn, d = 0.62) {
  const n = progress(t, start, d, out);
  if (n === 1) return fn();
  if (!n) return;
  clip(x - 40, y - size * 1.08, 1800, size * 1.37, () => at(0, (1 - n) * size * 1.34, 1, fn));
}

function title(t, start, str, x, y, size, col = ink, style = 'r', align = 'left') {
  rise(t, start, align === 'center' ? 0 : x, y, size, () => txt(str, x, y, size, col, style, align));
}

function head(t, start, a, b, y, size = 96, col = paper, accent = butter) {
  rise(t, start, 0, y, size, () => typeLine(a, b, W / 2, y, size, col, accent));
}

function mono(str, x, y, size, col, align = 'left') {
  txt(str, x, y, size, col, 'm', align, 0.065);
}

function label(t, start, str, x, y, color) {
  const n = progress(t, start, 0.48, out);
  alpha(n, () => {
    at(x, y + 16 * (1 - n), 1, () => {
      branch(17, -8, 32, color);
      mono(str, 52, 0, 21, color);
    });
  });
}

function branch(x, y, size, col) {
  at(x, y, size / 32, () => {
    path('M-9 -9V8 M9 -7C9 4 -8 -2 -8 8', col, 2.6);
    for (const [a, b] of [
      [-9, -11],
      [-9, 11],
      [9, -10],
    ])
      ring(a, b, 3.8, col, 2.6);
  });
}

// Crops in scenes.mjs use native pixels. All tour captures share one
// window size except the patch behind the issue dialog and the guide crop.
const captures = {
  overviewLight: ['tour/overview-light.webp'],
  overviewDark: ['tour/overview-dark.webp'],
  threadDark: ['tour/thread-dark.webp'],
  threadLight: ['tour/thread-light.webp'],
  review: ['tour/review-dark.webp'],
  code: ['tour/code-dark.webp'],
  issue: ['tour/issue-light.webp'],
  patch: ['tour/issue-underlay-light.webp', 810, 327],
  env: ['tour/environment-dark.webp'],
  work: ['work-light.png', 1794, 1365],
};
const images = {};
for (const [key, [file, width = 2760, height = 1760]] of Object.entries(captures)) {
  const img = await loadImage(root + file);
  if (img.width !== width || img.height !== height) {
    throw new Error(
      `${file} measures ${img.width} × ${img.height}. Expected ${width} × ${height}. Check the crops in scenes.mjs.`
    );
  }
  images[key] = img;
}

function shot(name, sx = 0, sy = 0, w = 2760, h = 1760, x = 0, y = 0, z = 1) {
  ctx.drawImage(images[name], sx, sy, w, h, x, y, w * z, h * z);
}

function windowUI(name, x, y, w, angle = 0, sx = 0, sy = 0, sw = 2760, sh = 1760, r = 23, drop = 44) {
  const h = (w * sh) / sw;
  at(
    x,
    y,
    1,
    () => {
      shadow(
        0,
        0,
        w,
        h,
        r,
        drop * 0.52,
        drop,
        '#030e2966',
        name === 'overviewLight' || name === 'issue' ? paper : '#282522'
      );
      clip(0, 0, w, h, () => shot(name, sx, sy, sw, sh, 0, 0, w / sw), r);
      box(0, 0, w, h, '#0f294838', r, 1.5);
      box(1, 1, w - 2, h - 2, '#ffffff35', r - 1, 1);
    },
    angle
  );
}

const rdata = read(root + 'end-grain.svg', 'utf8');
const rings = Array.from(rdata.matchAll(/<path id="ring\d".*? d="(.*?)"/g), (m) => new Path2D(m[1]));
const fields = {
  bone: ['#fff7de', '#f6eaca', '#9f7635', 1180, 485, -0.38, 0.18],
  royal: ['#1755d4', '#082f8b', '#91c5ff', 1080, 455, -0.32, 0.24],
  midnight: ['#143563', '#061729', '#698dc9', 270, 595, 0.55, 0.23],
  dusk: ['#133f93', '#081d49', '#95b6fd', 1170, 300, 0.24, 0.23],
  fern: ['#c7f3d2', '#84dbb9', '#157961', 362, 370, -0.18, 0.22],
  gold: ['#ffe486', '#ffba59', '#9c521e', 1100, 480, 0.41, 0.23],
  linen: ['#fff8e8', '#f5e5bd', '#b7863c', 270, 660, -0.34, 0.21],
  cobalt: ['#1554d5', '#052d85', '#92d4ff', 800, 415, -0.2, 0.25],
};
const bgs = {};

function bg(k) {
  if (!bgs[k]) {
    const [hi, lo, col, x, y, a, opacity] = fields[k],
      old = ctx,
      b = createCanvas(W, H);
    ctx = b.getContext('2d');
    config();
    const gradient = ctx.createRadialGradient(x, y, 30, x, y, 1540);
    gradient.addColorStop(0, hi);
    gradient.addColorStop(1, lo);
    box(0, 0, W, H, gradient);
    at(
      x,
      y,
      1,
      () => {
        for (let j = 0; j < 44; j++) {
          const zoom = 0.59 + j * 0.235 + j * j * 0.0035 + (j % 4 === 2 ? 0.111 : 0);
          const thick = j % 4 === 0 ? 1.55 : 1.12;
          alpha(opacity * Math.max(0.1, 1 - j / 48), () =>
            at(
              -j * 1.1,
              j * 1.8,
              zoom,
              () => path(rings[Math.floor(j / 9) % 4], col, thick / zoom),
              j * 0.0022,
              zoom * 1.17
            )
          );
        }
      },
      a
    );
    bgs[k] = b;
    ctx = old;
  }
  ctx.drawImage(bgs[k], 0, 0);
}

const birdSVG = read(root + 'wren.svg', 'utf8');
const wrenPaths = Object.fromEntries(
  Array.from(birdSVG.matchAll(/<path id="([^"]+)".*? d="([^"]+)"/g), (m) => [m[1], new Path2D(m[2])])
);

function wren(x, y, w, col, wing, eye, t = 0, jump = 0, face = 1) {
  at(x, y, w / 760, () => {
    ctx.scale(face, 1);
    ctx.translate(-667, -628);
    const draw = (id, co = col) => path(wrenPaths[id], co);
    draw('branch');
    draw('leaf');
    draw('leaf-vein', wing);
    at(56, 0, 1, () => {
      ctx.translate(586, 808);
      ctx.translate(0, -jump * 260);
      ctx.rotate(jump * -0.16);
      const flex = bell(t, 1.18, 0.096) + bell(t, 3.38, 0.096);
      ctx.scale(1 + flex * 0.039, 1 - flex * 0.1);
      ctx.translate(-586, -808);
      group(() => {
        ctx.translate(427, 563);
        ctx.rotate(0.18 * bell(t, 0.44, 0.12) - 0.16 * bell(t, 1.3, 0.13) + 0.2 * bell(t, 3.53, 0.18));
        ctx.translate(-427, -563);
        draw('tail');
      });
      draw('left-leg');
      draw('right-leg');
      draw('body');
      group(() => {
        ctx.clip(wrenPaths.body);
        ctx.translate(620, 590);
        ctx.rotate(0.15 * bell(t, 0.52, 0.18) + jump * 0.35);
        ctx.translate(-620, -590);
        draw('wing-shape', wing);
      });
      const blink = Math.max(0.07, 1 - bell(t, 0.81, 0.054) - bell(t, 2.58, 0.06) - bell(t, 4.58, 0.06));
      at(
        746,
        482,
        1,
        () => {
          ctx.translate(-746, -482);
          draw('eye-shape', eye);
        },
        0,
        blink
      );
    });
  });
}

function brand(x, y, w, col = ink, t = 0) {
  at(x, y, w / 189, () => {
    wren(36, 0, 80, col, col === ink ? blue : '#e4d3aa', col === ink ? paper : ink, t);
    txt('Perch', 88, 25, 69, col);
  });
}

const marks = {},
  app = read(local('../../crates/perch-app/src/icons.rs'), 'utf8');
for (const [name, icon] of [
  ['Claude Code', 'CLAUDE'],
  ['Codex', 'OPENAI'],
  ['Gemini', 'GEMINI'],
]) {
  const match = app.match(new RegExp('const ' + icon + '_MARK:\\s*&str\\s*=\\s*"([^"]+)"'));
  if (!match) throw new Error('Missing ' + icon + '_MARK in perch-app/src/icons.rs');
  marks[name] = new Path2D(match[1]);
}
for (const name of ['GitHub', 'GitLab', 'Bitbucket', 'OpenCode']) {
  const svg = read(local('node_modules/simple-icons/icons/' + name.toLowerCase() + '.svg'), 'utf8');
  marks[name] = new Path2D(svg.match(/ d="([^"]+)"/)[1]);
}

function logo(k, x, y, w, col) {
  at(x - w / 2, y - w / 2, w / 24, () => path(marks[k], col));
}

function spark(x, y, w, col, a = 0) {
  at(
    x,
    y,
    w / 24,
    () => {
      ctx.translate(-12, -12);
      path(marks.Gemini, col);
    },
    a
  );
}

function doodle(x, y, w, h, col, p, rot = -0.06, sw = 7) {
  if (p <= 0) return;
  at(
    x,
    y,
    1,
    () => {
      const d =
        'M' +
        0.14 * w +
        ' ' +
        -0.448 * h +
        ' C' +
        [
          [-0.27 * w, -0.67 * h],
          [-0.56 * w, -0.24 * h],
          [-0.511 * w, 0.095 * h],
          [-0.46 * w, 0.707 * h],
          [0.385 * w, 0.588 * h],
          [0.5 * w, 0.118 * h],
          [0.614 * w, -0.37 * h],
          [0.27 * w, -0.626 * h],
          [-0.108 * w, -0.454 * h],
        ]
          .map((a, i) => (i && i % 3 === 0 ? ' C' : ' ') + a.join(' '))
          .join('');
      path(d, col, sw, p);
    },
    rot
  );
}

const mousePath = new Path2D('M0 0 Q-1 -2 2 -1 L36 24 Q38 26 35 27 L21 28 L15 42 Q13 45 12 41 Z');

function cursor(x, y, t, clicks = [], a = 1, sz = 1) {
  alpha(a, () => {
    let zoom = 1;
    for (const st of clicks) {
      const q = progress(t, st, 0.55, out);
      if (t >= st && q < 1)
        alpha(1 - progress(t, st + 0.08, 0.42), () => {
          ring(x, y, 8 + q * 45, coral, 3.6);
          ring(x, y, 5 + q * 36, '#ffe37c', 2);
        });
      zoom -= 0.26 * bell(t, st, 0.074);
    }
    at(x, y, sz * zoom, () => {
      group(() => {
        ctx.shadowBlur = 9;
        ctx.shadowColor = '#0000005a';
        ctx.shadowOffsetY = 5;
        path(mousePath, '#071329', 7);
      });
      path(mousePath, '#fffefa', 6);
      path(mousePath, '#101c32');
    });
  });
}

function move(t, keys) {
  let prev = keys[0];
  for (const next of keys.slice(1)) {
    if (t < next[0]) {
      const f = progress(t, prev[0], next[0] - prev[0], cubic);
      return [mix(prev[1], next[1], f), mix(prev[2], next[2], f) + (next[3] || 0) * Math.sin(f * PI)];
    }
    prev = next;
  }
  return prev.slice(1, 3);
}

function pointer(t, keys, clicks, a = 1, scale = 1) {
  cursor(...move(t, keys), t, clicks, a, scale);
}

function swipe(col = butter, len = 0.63, dir = 1) {
  return {
    duration: len,
    draw(t, when, nxt) {
      const p = progress(t, when - len * 0.5, len, cubic);
      if (p === 1) return nxt();
      if (p === 0) return;
      const x = mix(-500, 2170, p);
      for (const [off, color] of [
        [0, col],
        [-106, null],
      ])
        group(() => {
          ctx.translate(dir === 1 ? 0 : W, 0);
          ctx.scale(dir, 1);
          ctx.beginPath();
          ctx.moveTo(-300, 0);
          ctx.lineTo(x + off + 155, 0);
          ctx.bezierCurveTo(x + off + 275, 245, x + off - 198, 490, x + off - 130, 900);
          ctx.lineTo(-300, 900);
          ctx.closePath();
          if (color) paint(color);
          else {
            ctx.clip();
            ctx.scale(dir, 1);
            ctx.translate(dir === 1 ? 0 : -W, 0);
            nxt();
          }
        });
    },
  };
}

function iris(x = W / 2, y = H / 2, col = butter, len = 0.68) {
  return {
    duration: len,
    draw(t, when, nxt) {
      const p = progress(t, when - len / 2, len, cubic);
      if (!p) return;
      if (p === 1) return nxt();
      const r = p * (Math.hypot(Math.max(x, W - x), Math.max(y, H - y)) + 200);
      ring(x, y, r, col);
      if (r > 80)
        group(() => {
          ctx.beginPath();
          ctx.arc(x, y, r - 80, 0, TAU);
          ctx.clip();
          nxt();
        });
    },
  };
}

export {
  H,
  ctx,
  Path2D,
  ink,
  blue,
  sky,
  paper,
  butter,
  coral,
  navy,
  clamp,
  mix,
  slide,
  out,
  cubic,
  progress,
  beat,
  bell,
  pop,
  group,
  at,
  alpha,
  box,
  ring,
  clip,
  path,
  line,
  shadow,
  tw,
  txt,
  typeLine,
  title,
  head,
  mono,
  label,
  branch,
  shot,
  windowUI,
  bg,
  wren,
  brand,
  logo,
  spark,
  doodle,
  pointer,
  swipe,
  iris,
};
