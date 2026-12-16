import {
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
} from './drawing.mjs';

// Durations and keyframes are in seconds, relative to each scene. Mark
// moments when the UI settles so the encoder refreshes small text in full.
export const scenes = [
  { draw: opening, duration: 5.26, keys: [0, 0.96, 3.1] },
  { draw: inbox, duration: 5.74, keys: [0, 2.08] },
  { draw: discussion, duration: 5, keys: [0.52, 2.91], enter: swipe() },
  { draw: agentChat, duration: 14, keys: [0.53, 7.01, 8.1], enter: iris(264, 667, blue) },
  { draw: agents, duration: 4.5, keys: [0.85, 2.45], enter: swipe(coral) },
  { draw: review, duration: 9.5, keys: [0.51, 1.3], enter: swipe(butter, 0.62, -1) },
  { draw: drafts, duration: 5, keys: [0.55, 2.82], enter: iris(1400, 728, ink) },
  { draw: navigation, duration: 9.5, keys: [0.5, 4.16, 8.56], enter: swipe(blue) },
  { draw: issue, duration: 6, keys: [0.45, 3.45], enter: swipe(butter, 0.72, -1) },
  { draw: branchGraph, duration: 4.5, keys: [0.46, 3.05], enter: iris(1134, 660, paper) },
  { draw: worktree, duration: 6, keys: [0.58, 3.82], enter: swipe() },
  { draw: ssh, duration: 9, keys: [0.61, 2.42], enter: swipe(blue, 0.65, -1) },
  { draw: closing, duration: 6, keys: [0.62, 1.4, 3.1], enter: iris(943, 754, butter, 0.88) },
];

// The closing shot returns to these same windows and title to loop.
function openingWindows(d, q) {
  windowUI(
    'overviewLight',
    1040 - 38 * d + 610 * q,
    -114 - 30 * d - 300 * q,
    695,
    0.137 + 0.15 * q,
    0,
    0,
    640,
    1724,
    24,
    60
  );
  windowUI(
    'code',
    833 + 10 * d + 900 * q,
    252 - 88 * d - 100 * q,
    1390,
    -0.103 + 0.12 * q,
    0,
    0,
    1540,
    1100,
    26,
    60
  );
  windowUI(
    'threadLight',
    968 - 40 * d + 1040 * q,
    529 - 53 * d + 200 * q,
    1460,
    0.063 + 0.11 * q,
    776,
    658,
    1560,
    680,
    22,
    64
  );
}

function openingTitle(t) {
  txt('Agent PRs', 78, 409, 201, paper, 'r');
  at(315, 564, 0.77 + 0.23 * progress(t, 0.04, 0.49, pop), () => txt('suck.', -189, 92, 249, butter, 'i'), -0.044);
}

function opening(t) {
  bg('royal');
  const q = progress(t, 2.16, 0.72, cubic),
    f = progress(t, 4.34, 0.92, cubic);
  const d = progress(t, 0, 0.87, out);
  if (q < 1) {
    openingWindows(d, q);
  }
  at(-850 * f, 0, 1, () => {
    brand(88, 109, 223, paper, t);
    if (q < 1)
      alpha(1 - progress(t, 2.1, 0.37), () =>
        at(0, -190 * q, 1, () => {
          openingTitle(t);
          doodle(343, 583, 537, 264, coral, progress(t, 0.46, 0.54, out), -0.103, 8);
          const star = progress(t, 0.76, 0.5, pop);
          if (star > 0) {
            spark(650, 480, 43 * star, butter, 0.3);
            spark(690, 447, 20 * star, paper, 0.18);
          }
        })
      );
    if (t >= 2.12) {
      title(t, 2.19, 'Review them', 83, 391, 161, paper);
      title(t, 2.33, 'in one app.', 83, 559, 170, butter, 'i');
      for (const [i, x, str] of [
        [0, 95, 'Git'],
        [1, 292, 'LSP'],
        [2, 513, 'Agents'],
      ]) {
        const a = progress(t, 2.88 + i * 0.2, 0.43, out);
        alpha(a, () =>
          at(x, 732 + 26 * (1 - a), 1, () => {
            if (i === 0) branch(17, -15, 38, paper);
            if (i === 1) path('M11 -31 L-4 -15 11 0 M32 -31 L47 -15 32 0 M28 -38 L17 7', paper, 3.6);
            if (i === 2) {
              spark(17, -15, 41, paper);
              spark(36, -32, 16, paper);
            }
            txt(str, i === 1 ? 65 : 52, 0, 44, paper, 600);
            if (i) txt('+', -59, -1, 36, sky, 500);
          })
        );
      }
      path('M92 625 Q 325 600 620 622 Q 577 631 544 641', coral, 7, progress(t, 2.65, 0.61, out));
    }
  });
  if (t > 2.16) {
    const n = progress(t, 2.18, 0.88, cubic);
    windowUI(
      'overviewLight',
      mix(1780 - 960 * n, 228, f),
      mix(125, 86, f),
      mix(1530, 1144, f),
      -0.053 * (1 - f),
      0,
      0,
      2760,
      1760,
      21,
      50
    );
  }
}

function inbox(t) {
  bg('royal');
  const p = progress(t, 0.94, 1.04, cubic);
  const x = mix(228, 732, p),
    y = mix(86, 94, p),
    w = mix(1144, 2160, p);
  alpha(progress(t, 1, 0.35), () => brand(83, 100, 186, paper, t));
  title(t, 1.16, 'Your Git', 85, 274, 141, paper);
  title(t, 1.28, 'inbox.', 85, 412, 154, butter, 'i');
  alpha(progress(t, 1.6, 0.5), () => txt('Browse pull requests across', 91, 505, 38, paper, 500));
  let k = 0;
  for (const [name, y1] of [
    ['GitHub', 589],
    ['GitLab', 679],
    ['Bitbucket', 769],
  ]) {
    const n = progress(t, 1.76 + 0.38 * k, 0.58, out);
    alpha(n, () =>
      at(123 - 60 * (1 - n), y1, 1, () => {
        logo(name, 0, 0, 54, paper);
        txt(name, 55, 17, 52, paper, 600);
      })
    );
    k++;
  }
  windowUI('overviewLight', x, y, w, 0, 0, 0, 2760, 1760, 21, 50);
  if (t > 3) {
    const a = beat(t, 3.35, 5.35, 0.3);
    const z = w / 2760;
    at(x, y, z, () => {
      alpha(a, () => box(85, 24, 113, 65, '#114eca12', 22));
      alpha(a, () => box(85, 24, 113, 65, '#0645ae71', 22, 3));
    });
    pointer(
      t,
      [
        [3.2, 1215, 630],
        [4.22, 933, 260, -30],
        [4.87, 1179, 255, -27],
        [5.49, 1400, 382, -15],
      ],
      [],
      a
    );
  }
}

function discussion(t) {
  bg('bone');
  head(t, -0.09, 'Threaded discussions, ', 'line by line.', 141, 99, ink, blue);
  const x = 100,
    y = 212,
    w = 1400,
    h = 750;
  const fold = progress(t, 2.22, 0.6, cubic);
  shadow(x, y, w, h, 23, 22, 42, '#5f451e55');
  clip(
    x,
    y,
    w,
    h,
    () => {
      const s = w / 1448;
      at(x, y - 375 * s * fold, s, () => {
        shot('overviewLight', 640, 0, 1448, 442);
        shot('overviewLight', 640, 442, 1448, 68, 0, 442);
        // The thread expands under the line. Use the continuation below the same diff.
        clip(0, 510, 1448, 618 * fold, () => {
          shot('overviewLight', 640, 510, 1448, 285, 0, 510);
          shot('overviewLight', 640, 1090, 1448, 331, 0, 795);
          for (let i = 0; i < 3; i++) ring(394 + i * 10, 750, 2.85, '#8a8576');
        });
        shot('threadLight', 640, 1428, 1448, 332, 0, 510 + 618 * fold);
        const u = progress(t, 0.81, 0.57, out);
        if (u > 0) {
          box(919, 384, 252 * u, 52, '#ffcf32a0', 7);
          clip(919, 384, 252 * u, 52, () => {
            group(() => {
              ctx.globalCompositeOperation = 'multiply';
              shot('overviewLight', 1559, 384, 252, 52, 919, 384);
            });
          });
          path('M919 438 Q1015 432 1169 438', '#ed6335', 4, u);
        }
        if (!fold) {
          shot('overviewLight', 1230, 452, 41, 44, 150, 452);
          path('M166 465 L175 474 L166 483', '#6b665a', 2.6);
        }
      });
    },
    23
  );
  box(x, y, w, h, '#3f352339', 23, 1.6);
  pointer(
    t,
    [
      [0.08, 1475, 781],
      [0.82, 1238, 627, -31],
      [1.38, 1238, 627],
      [2.15, 264, 667, -85],
      [2.35, 264, 667],
      [3.04, 203, 821, 12],
    ],
    [2.22],
    beat(t, 0.1, 2.54, 0.38)
  );
}

// Pixel widths of the typed lines and row boundaries within the thread crop.
const rowWidths = [759, 1228, 770, 1234];
const cuts = [
  [0, 145],
  [145, 291],
  [291, 436],
  [436, 583],
];

function agentChat(t) {
  bg('midnight');
  const b = progress(t, 6.06, 0.78, cubic),
    p = progress(t, -0.11, 0.74, cubic);
  const first = 1 - progress(t, 5.95, 0.39);
  alpha(first, () => head(t, -0.14, 'Ask Claude about ', 'line 56.', 157, 103, paper, butter));
  alpha(1 - first, () => head(t, 6.06, 'Bring Codex into ', 'the same thread.', 130, 92, paper, butter));
  const Y = 281 - 85 * b + 150 * (1 - p);
  const X = 95,
    S = 1410 / 1560;
  let height = 70,
    rows = [];
  const starts = [0.28, 2.84, 6.51, 9.12];
  const delays = [0.52, 1.03, 0.48, 1.01];
  for (let i = 0; i < 4; i++) {
    const inAt = starts[i],
      a = progress(t, inAt, 0.5, out);
    const [y0, y1] = cuts[i];
    const h = (y1 - y0) * a;
    rows.push({ i, a, y: height, h, src: y0, t: t - inAt - delays[i] });
    height += h;
  }
  const bottom = height + 100 * (1 - progress(t, 11.35, 0.54, cubic));
  shadow(X, Y, 1410, bottom * S, 22, 27, 46, '#020b1d77', '#29251f');
  clip(
    X,
    Y,
    1410,
    bottom * S,
    () => {
      at(X, Y, S, () => {
        box(0, 0, 1560, bottom, '#3a3220');
        shot('overviewDark', 776, 442, 1196, 68, 0, 0);
        shot('overviewDark', 1795, 442, 140, 68, 1196, 0, 1);
        shot('overviewDark', 1990, 442, 74, 68, 1486, 0);
        shot('overviewDark', 1830, 442, 94, 68, 1336, 0, 1.035);
        box(0, 0, 1560, 70, '#302b22');
        shot('overviewDark', 788, 451, 420, 48, 9, 9);
        shot('overviewDark', 1940, 451, 104, 48, 1430, 9);
        line(0, 69, 1560, 69, '#4a453a', 1.5);
        for (const { i, a, y, h, src, t: wait } of rows) {
          if (!a) continue;
          clip(0, y, 1560, h, () => {
            shot('threadDark', 776, 658 + src, 1560, 66, 0, y);
            shot('threadDark', 776, 658 + src + 66, 75, 79, 0, y + 66);
            if (wait >= 0) {
              const n = clamp(wait / (i % 2 ? 1.18 : 1.94)),
                width = rowWidths[i],
                pace = slide(n) * 0.36 + 0.64 * n;
              const pos = n === 1 ? width : Math.round((pace * width) / 15) * 15;
              clip(76, y + 66, 6 + pos, 78, () => shot('threadDark', 852, 658 + src + 66, 1460, 79, 76, y + 66));
              if (n < 1) line(87 + pos, y + 84, 87 + pos, y + 116, butter, 2.4);
              if (i === 1 || i === 3) {
                const h = progress(wait, 1.37, 0.49, out),
                  end = i === 1 ? 316 : 314;
                if (h)
                  path(
                    'M82 ' + (y + 64) + ' q ' + [(end - 82) * 0.5 * h, 4, (end - 82) * h, 0].join(' '),
                    butter,
                    3
                  );
              }
            } else if (i % 2)
              for (let j = 0; j < 3; j++) ring(93 + j * 21, y + 102 - 4 * Math.sin(wait * 9 - j * 1.4), 5, paper);
            else if (a > 0.6) line(84, y + 84, 84, y + 116, butter, 2.4);
          });
        }
        shot('threadDark', 776, 1241, 1560, 100, 0, height);
        const underline = progress(t, 11.28, 0.53, out);
        if (underline > 0) path('M120 627 Q209 622 299 627', butter, 4, underline);
      });
    },
    22
  );
  box(X, Y, 1410, bottom * S, '#fff6db57', 22, 1.5);
  if (b < 1) {
    const d = progress(t, 2.55, 0.52, pop);
    alpha(d * (1 - b), () =>
      at(800, 784, d, () => {
        logo('Claude Code', -97, 0, 40, coral);
        txt('Claude Code', -62, 11, 35, paper, 600);
      })
    );
  }
  if (t > 11) {
    const f = progress(t, 11.63, 0.66, out);
    alpha(f, () => {
      at(779, 849 + (1 - f) * 22, 1, () => {
        path('M-176 -7 v-10 a9 9 0 0 1 18 0 v10', butter, 2.7);
        box(-180, -9, 26, 19, butter, 4, 2.7);
        txt('Your chat stays off the PR.', -136, 10, 32, paper, 500);
      });
    });
  }
}

function agents(t) {
  bg('cobalt');
  head(t, -0.12, 'Agent chat and ', 'code reviews.', 150, 122);
  const q = progress(t, 0.2, 0.54, out);
  alpha(q, () =>
    txt(
      'Like Claude Desktop or Codex Desktop, right in the diff.',
      800,
      246 + 38 * (1 - q),
      44,
      paper,
      500,
      'center'
    )
  );
  const name = ['Claude Code', 'Codex', 'Gemini', 'OpenCode'];
  const fill = [coral, paper, butter, '#9de5d7'];
  for (let i = 0; i < 4; i++) {
    const x = 260 + i * 360;
    const r = progress(t, 0.05 + 0.1 * i, 0.69, cubic);
    const p = new Path2D('M800 970 V865 C800 789 ' + x + ' 837 ' + x + ' 716');
    path(p, fill[i], 4.5, r);
    const f = progress(t, 0.13 + 0.1 * i, 0.68);
    if (f && f < 1) path(p, fill[i], 13, 0.045, f * 0.95);
  }
  for (let i = 0; i < 4; i++) {
    const a = progress(t, 0.41 + 0.24 * i, 0.73, pop),
      x = 260 + i * 360;
    if (a === 0) continue;
    alpha(a, () =>
      at(
        x,
        464 + 82 * (1 - a),
        a,
        () => {
          ring(0, 0, 130, '#053383');
          ring(0, 0, 130, fill[i], 3);
          ring(0, 0, 118, fill[i]);
          logo(name[i], 0, 0, 117, ink);
          ring(0, 252, 11, fill[i]);
          ring(0, 252, 6, ink);

          txt(name[i], 0, 207, 44, paper, 600, 'center');
        },
        0.12 * (1 - a)
      )
    );
  }
  for (let i = 0; i < 3; i++) {
    const p = progress(t, 1.65 + 0.22 * i, 0.56, pop);
    if (p > 0) spark(440 + i * 360, 467, 38 * p, fill[i], 0.5 * progress(t, 2.91, 0.68));
  }
}

function review(t) {
  bg('linen');
  const appears = progress(t, 0.84, 0.38, out);
  const x = 800,
    y = 30,
    s = 0.77,
    left = 1768;
  const first = 1 - progress(t, 4.28, 0.4);
  label(t, -0.18, 'MULTI-AGENT REVIEW', 89, 186, blue);
  alpha(first, () => {
    title(t, 0.04, 'Two agents.', 85, 361, 135);
    title(t, 0.17, 'One diff.', 85, 521, 149, blue, 'i');
    alpha(progress(t, 1.75, 0.6), () => {
      txt('Choose a model and effort', 90, 634, 41, ink, 500);
      txt('for each reviewer.', 90, 685, 41, ink, 500);
    });
  });
  alpha(1 - first, () => {
    title(t, 4.34, 'Tell them', 85, 373, 142);
    title(t, 4.48, 'what to check.', 85, 513, 133, blue, 'i');
    const z = progress(t, 5.51, 0.8, out);
    path('M95 569 Q270 534 620 575 Q609 547 590 535 M620 575 Q579 579 557 599', coral, 5, z);
  });
  const entrance = progress(t, -0.24, 0.65, out);
  const aX = x + 80 * (1 - entrance);
  shadow(aX, y, 764, 960, 27, 32, 50, '#26170755');
  const menuX = 1804,
    menuY = 94;
  clip(
    aX,
    y,
    764,
    960,
    () => {
      at(aX, y, s, () => {
        ctx.translate(-left, 0);
        shot('overviewDark', left, 0, 992, 1240, left, 0);
        alpha(appears, () => box(left, 92, 1000, 1200, '#100d097a'));
        if (appears) {
          alpha(appears, () =>
            at(menuX, menuY - 20 * (1 - appears), 1, () => {
              shadow(0, 0, 860, 986, 31, 18, 32, '#00000050', '#2b2923');
              clip(
                0,
                0,
                860,
                986,
                () => {
                  shot('review', 1804, 94, 860, 986);
                  // Leave the two checkboxes empty until the pointer lands.
                  for (let i = 0; i < 2; i++) {
                    const h = 228 + i * 68,
                      p = progress(t, 2.17 + i * 0.99, 0.25, pop);
                    if (p < 1) shot('review', 1834, 458, 32, 34, 30, h);
                    if (p > 0) at(46, h + 17, p, () => shot('review', 1834, 322 + i * 68, 32, 34, -16, -17));
                    const lit = beat(t, 1.81 + i * 0.99, 2.56 + i * 0.99, 0.2);
                    alpha(lit, () => box(14, h - 13, 832, 60, '#ffffff0f', 9));
                  }
                  const phrase = 'Check retention under heavy writes.';
                  if (t >= 5.27) {
                    box(34, 606, 792, 116, '#24231f', 11);
                    box(30, 600, 800, 126, t < 8.24 ? '#ffde60' : '#968971', 19, t < 8.24 ? 3 : 1.5);
                    const cur = Math.min(phrase.length, Math.floor(clamp((t - 5.51) / 2.04) * phrase.length));
                    const typed = phrase.slice(0, cur);
                    txt(typed, 49, 648, 30, '#e7e3d8', 400, 'left', 0);
                    if (t < 7.6 || (t < 8.15 && Math.cos(t * 10) > 0.1)) {
                      const cx = 52 + tw(typed, 30, 400, 0);
                      line(cx, 622, cx, 655, butter, 2);
                    }
                  }
                  alpha(beat(t, 8.15, 8.95, 0.23), () => {
                    box(651, 776, 179, 57, '#ffdc474d', 11);
                    box(647, 772, 187, 65, butter, 13, 3);
                  });
                },
                30
              );
            })
          );
        }
      });
    },
    27
  );
  box(aX, y, 764, 960, '#ffffff6a', 27, 2);
  pointer(
    t,
    [
      [0, 1260, 448],
      [0.77, 1427, 75, -41],
      [1.06, 1427, 75],
      [2.05, 866, 292, -39],
      [2.41, 866, 292],
      [3.05, 865, 345, -3],
      [3.52, 865, 345],
      [4.12, 1319, 336, -50],
      [4.44, 1319, 336],
      [5.23, 988, 601, 12],
      [5.53, 988, 601],
      [6.06, 1343, 674, 10],
      [7.68, 1343, 674],
      [8.44, 1400, 728, 6],
      [9.02, 1400, 728],
    ],
    [0.84, 2.17, 3.16, 5.27, 8.61],
    beat(t, 0.09, 8.82, 0.26)
  );
}

function drafts(t) {
  bg('fern');
  head(t, -0.15, 'Findings start as ', 'drafts.', 188, 125, ink, blue);
  const z = progress(t, 0.75, 0.63, pop);
  for (let i = 0; i < 2; i++) {
    const y = 367 + 186 * i,
      l = progress(t, 0.13 + i * 0.21, 0.48, pop);
    const d = 'M309 ' + y + ' C482 ' + y + ' 393 461 540 461 H670';
    path(d, ink, 4, progress(t, 0.36 + i * 0.21, 0.69, cubic));
    const h = progress(t, 0.47 + i * 0.22, 1.2);
    if (h && h < 1) path(d, blue, 17, 0.05, 0.94 * h);
    ring(514, 461, 11 * z, ink);
    if (l > 0)
      at(237, y, l, () => {
        ring(0, 0, 78, ink);
        ring(0, 0, 73, i ? paper : coral);
        logo(i ? 'Codex' : 'Claude Code', 0, 0, 78, ink);
      });
  }
  if (z > 0)
    at(
      983,
      453,
      z,
      () => {
        group(() => {
          ctx.shadowBlur = 39;
          ctx.shadowOffsetY = 17;
          ctx.shadowColor = '#10444245';
          box(-445, -153, 890, 306, paper, 30);
        });
        box(-445, -153, 890, 306, ink, 30, 3);
        at(-376, -82, 1, () => {
          path('M-18 -16 h36 q5 0 5 6 v20 q0 5 -5 5 H-5 L-17 25 V15 H-18 q-5 0 -5 -5 V-10 q0 -6 5 -6 Z', ink, 3.5);
          line(-12, -4, 11, -4, ink, 3);
          line(-12, 5, 5, 5, ink, 3);
        });
        txt('snapshot_manager.rs', -323, -72, 31, ink, 'm');
        txt('R56', 79, -72, 30, blue, 'm');
        box(225, -111, 170, 57, butter, 30);
        mono('DRAFT', 310, -73, 28, ink, 'center');
        line(-444, -19, 444, -19, '#d6ceba', 2);
        txt('A long-lived snapshot can hold back', -391, 52, 48, ink, 600);
        txt('compaction.', -391, 111, 48, ink, 600);
      },
      -0.035 * (1 - z)
    );
  const a = progress(t, 2.15, 0.6, out);
  alpha(a, () => at(0, (1 - a) * 50, 1, () => typeLine('You choose ', 'what to post.', 800, 780, 101, ink, blue)));
  const m = progress(t, 2.9, 0.58, out);
  path('M768 814 Q973 789 1244 810', blue, 5, m);
  const p = progress(t, 1.4, 0.48, pop);
  if (p > 0) {
    spark(1452, 252, 66 * p, blue, 0.27);
    spark(1494, 314, 31 * p, blue, -0.36);
  }
}

function keycap(t, x, y, w, label, delay) {
  const a = progress(t, delay, 0.29, pop),
    pressed = bell(t, delay + 0.47, 0.095);
  if (a > 0.01)
    at(x, y + 30 * (1 - a) + pressed * 6, a, () => {
      box(-w / 2, -30, w, 67, '#96a5c0', 13);
      box(-w / 2, -33, w, 63, pressed > 0.3 ? butter : paper, 13);
      txt(label, 0, 11, 31, ink, 700, 'center');
    });
}

function navigation(t) {
  bg('dusk');
  const p = progress(t, 3.49, 0.8, cubic);
  alpha(1 - progress(t, 3.35, 0.46), () => {
    head(t, -0.12, 'IDE navigation ', 'with LSP.', 103, 95);
    for (const [i, [x, str, key]] of [
      [89, 'Go to Definition', 'F12'],
      [508, 'Find All References', 'Shift + F12'],
      [1049, 'Call Hierarchy', 'Shift + Alt + H'],
    ].entries()) {
      const p = progress(t, 0.15 + i * 0.37, 0.47, out);
      alpha(p, () =>
        at(x, 178 + 23 * (1 - p), 1, () => {
          txt(str, 0, 0, 33, paper, 600);
          const x1 = tw(str, 33, 600) + 20,
            w = tw(key, 24, 'm') + 30;
          box(x1, -34, w, 47, '#061b4785', 10);
          box(x1, -34, w, 47, '#bfd5ff72', 10, 1.5);
          txt(key, x1 + 15, -2, 24, butter, 'm');
        })
      );
    }
  });
  if (t >= 3.25) {
    const n = progress(t, 3.66, 0.6, out);
    alpha(n, () =>
      at(-58 * (1 - n), 0, 1, () => typeLine('Who calls ', 'this function?', 93, 132, 101, paper, butter, 'left'))
    );
    keycap(t, 1133, 97, 118, 'Shift', 5.14);
    keycap(t, 1262, 97, 100, 'Alt', 5.23);
    keycap(t, 1370, 97, 84, 'H', 5.32);
  }
  const x = 82,
    y = 240 - 34 * p,
    w = 1436,
    h = 786;
  shadow(x, y, w, h, 25, 18, 40, '#00091b70', '#24231f');
  clip(
    x,
    y,
    w,
    h,
    () => {
      box(x, y, w, h, '#24231f');
      const z = mix(w / 2760, 0.875, p),
        v = 1 - progress(t, 2.78, 0.52, cubic);
      const py = y - 98 * p;
      at(x, py, z, () => {
        // Keep the two toolbars docked and move just the file tree.
        shot('code', 0, 0, 2760, 196);
        shot('code', 0, 196, 2088, 1124, 0, 196);
        const dx = mix(2760, 2088, progress(t, 1.1, 0.55, cubic) * v);
        clip(2070, 196, 690, 1220, () => {
          shot('code', 1416, 196, 672, 1124, 2088, 196);
          box(2070, 196, 690, 48, '#2b3842');
          box(2070, 244, 690, 528, '#24231f');
          box(2070, 772, 690, 48, '#3a2726');
          box(2070, 820, 690, 500, '#26372a');
        });
        shot('code', 2070, 196, 690, 1450, dx - 18, 196);
        if (t > 1.59 && t < 3.29) alpha(beat(t, 1.59, 2.7, 0.28), () => box(dx + 5, 275, 656, 64, butter, 9, 4.5));
        const highlight = progress(t, 4.43, 0.43, out);
        if (highlight > 0) {
          box(256, 383, 323 * highlight, 56, '#ffda5e24', 6);
          path('M259 443 Q394 437 570 442', butter, 4.6, highlight);
        }
      });
      const open = progress(t, 5.92, 0.64, cubic);
      if (open > 0) {
        const Y = H - 240 * open;
        group(() => {
          ctx.shadowColor = '#03050ac0';
          ctx.shadowBlur = 35;
          box(x, Y, w, 399, '#24231f');
        });
        const dz = w / 2088;
        // The bottom panel fits the full caller even on a narrower editor.
        shot('code', 0, 1320, 2088, 64, x, Y, dz);
        shot('code', 0, 1384, 1660, 115, x, Y + 64 * dz, w / 1660);
        const hit = progress(t, 6.88, 0.52, out);
        if (hit) box(x + 45, Y + 82, 1355 * hit, 47, '#ffc83123', 9);
        if (t > 7.3) path('M165 ' + (Y + 131) + ' q124 -4 264 1', butter, 3, progress(t, 7.31, 0.35, out));
        if (t > 7.48) path('M1031 ' + (Y + 131) + ' q124 -4 264 1', butter, 3, progress(t, 7.48, 0.38, out));
        if (t > 7.6)
          path(
            'M1239 ' + (Y + 144) + ' Q1102 ' + (Y + 226) + ' 820 ' + (Y + 147) + ' m18 -8 -24 5 12 21',
            butter,
            3.5,
            progress(t, 7.68, 0.53, out)
          );
      }
    },
    25
  );
  box(x, y, w, h, '#eaf1ff48', 25, 1.5);
  pointer(
    t,
    [
      [0, 834, 705],
      [1.02, 1497, 323, -77],
      [1.24, 1497, 323],
      [1.99, 1314, 431, 19],
      [2.53, 1301, 564, 11],
      [3.21, 1092, 691, 33],
      [4.35, 508, 477, -59],
      [4.66, 508, 477],
      [5.35, 660, 508, -3],
      [6.49, 660, 508],
      [7.12, 667, 741, 32],
      [7.88, 806, 788, 19],
    ],
    [1.1, 4.48],
    beat(t, 0.15, 7.83, 0.38),
    0.88
  );
}

function issue(t) {
  bg('gold');
  const p = progress(t, 2.62, 0.79, cubic),
    pop = progress(t, 2.43, 0.42, out);
  const h1 = 1 - progress(t, 2.55, 0.28);
  alpha(h1, () => head(t, -0.03, 'Start work from ', 'an issue.', 140, 110, ink, blue));
  alpha(1 - h1, () => head(t, 2.62, 'Create a ', 'Git worktree.', 140, 110, ink, blue));
  const x = 85,
    y = 214,
    w = 1430,
    h = 850;
  const z = mix(w / 2120, 1.3, p),
    px = 800 - 1700 * z;
  shadow(x, y, w, h, 26, 20, 50, '#5c341860');
  clip(
    x,
    y,
    w,
    h,
    () => {
      at(px, y, z, () => {
        shot('issue', 640, 0, 2120, 1150, 640, 0);
        shot('patch', 0, 0, 810, 327, 1300, 108);
        const f = progress(t, 0.66, 0.42, out) * (1 - progress(t, 2.13, 0.27));
        if (f > 0) {
          path('M1440 444 Q1500 434 1578 441', blue, 6, f);
          doodle(1514, 416, 166, 88, blue, progress(t, 1.11, 0.55, out) * f, -0.1, 4);
        }
        alpha(pop, () => box(640, 0, 2120, 1150, '#0a1a3559'));
        if (pop > 0)
          alpha(pop, () =>
            at(1700, 269 + 23 * (1 - pop), 0.9 + 0.1 * pop, () => {
              shadow(-380, -145, 760, 290, 32, 17, 34, '#17140d54');
              clip(-380, -145, 760, 290, () => shot('issue', 1320, 124, 760, 290, -380, -145), 32);
              box(-380, -145, 760, 290, '#504b391e', 32, 1.7);
              const c = beat(t, 4.19, 5.46, 0.3);
              alpha(c, () => {
                box(100, 45, 247, 62, '#0060ff32', 14);
                box(95, 40, 257, 72, blue, 16, 3);
              });
            })
          );
      });
    },
    26
  );
  box(x, y, w, h, '#69431142', 26, 1.8);
  pointer(
    t,
    [
      [0.03, 1102, 752],
      [1.01, 702, 519, -15],
      [1.36, 702, 519],
      [2.45, 1439, 261, -80],
      [2.87, 1439, 261],
      [4.12, 1134, 660, 65],
      [5.14, 1134, 660],
      [5.83, 1305, 589, -6],
    ],
    [2.43, 5.11],
    beat(t, 0.44, 5.54, 0.42)
  );
}

function branchGraph(t) {
  bg('cobalt');
  head(t, -0.06, 'Give your agent ', 'its own branch.', 177, 109);
  const main = progress(t, -0.04, 0.92, cubic);
  const secondary = progress(t, 0.99, 1.48, cubic);
  const d1 = 'M-10 452 H1610',
    d2 = 'M399 452 C720 452 527 704 813 704 H1298';
  path(d1, '#86bcff', 6, main);
  path(d2, butter, 8, secondary);
  for (const [x, y, d, col] of [
    [161, 452, 0.14, sky],
    [400, 452, 0.42, butter],
    [846, 452, 0.54, sky],
    [1260, 452, 0.64, paper],
    [822, 704, 1.76, butter],
    [1296, 704, 2.26, butter],
  ]) {
    const z = progress(t, d, 0.41, pop);
    ring(x, y, 23 * z, col);
    ring(x, y, 14 * z, '#0b40a5');
  }
  alpha(progress(t, 0.64, 0.46), () => txt('main', 158, 391, 46, paper, 'm'));
  const s = progress(t, 0.88, 0.56, pop);
  if (s > 0)
    at(1030, 388, s, () =>
      wren(0, 0, 239, paper, '#f3cc86', navy, t - 0.67, Math.max(0, 1 - progress(t, 0.89, 0.61, cubic)))
    );
  const br = progress(t, 1.67, 0.71, out);
  alpha(br, () =>
    at(808 + 45 * (1 - br), 621, 1, () => {
      branch(0, -16, 49, butter);
      txt('perch/issue-2233', 52, 0, 50, butter, 'm');
    })
  );
  const m = progress(t, 2.34, 0.64, pop);
  if (m > 0)
    at(1296, 704, m, () => {
      ring(0, 0, 63, butter);
      logo('Codex', 0, 0, 71, ink);
    });
  if (t > 2.41 && t < 3.46)
    alpha(1 - progress(t, 2.5, 0.89), () => ring(1296, 704, 66 + 47 * progress(t, 2.51, 0.9, out), butter, 3));
}

function worktree(t) {
  bg('bone');
  const n = progress(t, -0.17, 0.66, out);
  const a = progress(t, 2.93, 0.8, cubic);
  const col = ink;
  label(t, -0.15, 'ISSUE #2233', 87, 177, blue);
  title(t, 0.07, 'See what', 81, 379, 139, col);
  title(t, 0.19, 'changed.', 81, 533, 155, blue, 'i');
  alpha(progress(t, 0.93, 0.56), () => {
    txt('Read the agent’s report', 88, 646, 40, ink, 500);
    txt('and inspect the diff.', 88, 698, 40, ink, 500);
  });
  const x = 680 + 93 * (1 - n),
    y = 106,
    width = 1590,
    h = 987;
  shadow(x, y, width, h, 25, 20, 43, '#351f1a50');
  clip(
    x,
    y,
    width,
    h,
    () => {
      at(x, y, 0.91, () => {
        box(0, 0, 1800, 1100, '#ffffff');
        // Use the Field Guide's crop of the worktree, keeping the header pinned.
        shot('work', 0, 0, 1794, 92);
        clip(0, 92, 1794, 1000, () => {
          at(-326, -430 * a - 42, 1, () => {
            shot('work', 350, 126, 1444, 1239, 350, 126);
            const h = progress(t, 1.75, 0.55, out);
            if (h) path('M598 367 Q750 357 932 364', blue, 4, h);
            const high = progress(t, 3.97, 0.59, out);
            if (high) path('M1052 1012 Q1180 1007 1227 1012', blue, 4, high);
          });
        });
      });
      const wash = ctx.createLinearGradient(1470, 0, 1630, 0);
      wash.addColorStop(0, '#ffffff00');
      wash.addColorStop(1, '#fffffffa');
      box(1470, y, 150, h, wash);
    },
    25
  );
  box(x, y, width, h, '#55341a33', 25, 1.6);
  const f = progress(t, 0.55, 0.62, out);
  if (f > 0) path('M801 164 Q901 158 1050 165', blue, 4, f);
}

function ssh(t) {
  bg('midnight');
  const z = progress(t, 1.92, 0.41, out),
    p = progress(t, 2.05, 0.68, cubic),
    approach = progress(t, -0.25, 0.72, out);
  const x = 85 - 95 * (1 - approach),
    y = 15;
  const S = 1.104;
  shadow(x, y, 706, 870, 24, 25, 42, '#00000058', '#24231f');
  clip(
    x,
    y,
    706,
    870,
    () =>
      at(x, y, S, () => {
        shot('overviewDark', 0, 972, 640, 788);
        shot('overviewDark', 0, 0, 640, 112);
        alpha(z, () => box(0, 0, 640, 680, '#00000035'));
        if (z > 0)
          alpha(z, () =>
            at(16, 417 + 20 * (1 - z), 1, () => {
              shadow(0, 0, 528, 278, 35, 14, 26, '#03030368', '#302b22');
              clip(
                0,
                0,
                528,
                278,
                () => {
                  shot('env', 16, 1389, 528, 278);
                  const lit = beat(t, 3.07, 4.25, 0.23);
                  alpha(lit, () => box(13, 70, 502, 59, '#578dcc66', 11));
                  const pick = progress(t, 4.12, 0.23);
                  if (pick) {
                    alpha(pick, () => {
                      box(20, 24, 58, 34, '#2b2923');
                      shot('env', 38, 1402, 44, 40, 22, 73);
                    });
                  }
                },
                33
              );
            })
          );
      }),
    24
  );
  box(x, y, 706, 870, '#f6f2e45f', 24, 1.5);
  pointer(
    t,
    [
      [0, 194, 345],
      [1.43, 522, 825, -33],
      [2.06, 522, 825],
      [3.12, 393, 592, 14],
      [4.6, 393, 592],
      [5.2, 311, 713, -3],
    ],
    [1.93, 4.11],
    beat(t, 0.28, 4.61, 0.48)
  );
  label(t, 0, 'ENVIRONMENTS', 889, 167, sky);
  title(t, 0.16, 'Work locally.', 882, 332, 133, paper);
  title(t, 2.05, 'Or over SSH.', 882, 473, 130, butter, 'i');
  const a = progress(t, 4.18, 0.6, out);
  alpha(a, () =>
    at(888, 0, 1, () => {
      txt('Git, language servers, and agents', 0, 594 + 22 * (1 - a), 40, paper, 500);
      txt('run where your code lives.', 0, 647 + 22 * (1 - a), 40, paper, 500);
    })
  );
  const S1 = progress(t, 4.64, 0.51, pop),
    S2 = progress(t, 5.5, 0.47, pop);
  if (S1 > 0)
    at(943, 754, S1, () => {
      box(-39, -26, 78, 51, sky, 5, 4);
      path('M-37 25 L-50 34 H50 L37 25', sky, 4);
      path('M-12 -10 L-2 -1 -12 9 M5 10 H18', sky, 3.5);
    });
  if (S2 > 0)
    at(1409, 754, S2, () => {
      for (const y of [-19, 19]) {
        box(-43, y - 15, 86, 30, butter, 5, 4);
        ring(-27, y, 3.7, butter);
        line(-10, y, 23, y, butter, 3);
      }
    });
  if (t > 4.87) {
    const n = progress(t, 4.87, 0.85, cubic),
      flow = progress(t, 5.48, 1.15);
    path('M1023 754 H1330', sky, 3, n);
    if (flow > 0 && flow < 1) path('M1023 754 H1330', butter, 10, 0.08, 0.92 * flow);
    if (t > 6.65 && t < 7.8) path('M1330 754 H1023', paper, 10, 0.08, 0.92 * progress(t, 6.65, 1.16));
  }
}

function closing(t) {
  bg('royal');
  const a = progress(t, -0.1, 0.78, cubic),
    about = progress(t, 0.58, 0.52, out),
    outro = progress(t, 5.11, 0.89, cubic);
  const x = mix(440, 88, outro),
    y = mix(335, 109, outro),
    w = mix(664, 223, outro);
  if (a > 0)
    at(x, y, w / 189, () => {
      wren(36, 0, 80, paper, '#e4d3aa', ink, t - 0.52, (1 - a) * 1.3);
      if (about) alpha(about, () => txt('Perch', 88 + 24 * (1 - about), 25, 69, paper));
    });
  alpha(1 - progress(t, 4.96, 0.52), () => {
    const z = progress(t, 1.22, 0.56, out);
    alpha(z, () =>
      txt('Native code review for macOS and Linux.', 800, 564 + 34 * (1 - z), 50, paper, 500, 'center')
    );
    const p = progress(t, 1.86, 0.6, out);
    if (p > 0)
      at(800, 701 + (1 - p) * 40, 1, () =>
        alpha(p, () => {
          txt('perch.chat', -31, 20, 66, butter, 600, 'center');
          path('M157 11 L191 -23 M161 -23 H191 V7', butter, 5);
          path('M-181 47 Q-29 35 106 46', butter, 4, progress(t, 2.49, 0.56, out));
        })
      );
    for (const [x, y, w, d] of [
      [307, 296, 61, 0.82],
      [367, 243, 26, 1],
      [1243, 212, 59, 1.26],
      [1291, 261, 30, 1.43],
    ]) {
      const a = progress(t, d, 0.66, pop);
      if (a)
        spark(x, y, w * a * (1 - 0.17 * Math.sin((t + d) * 3)), butter, 0.11 + 0.19 * Math.sin(t * 2.4 + d * 4));
    }
  });
  if (outro) {
    const q = 1 - outro;
    at(1200 * q, 0, 1, () => openingWindows(0, 0));
    alpha(outro, () => at(0, 880 * q, 1, () => openingTitle(0)));
  }
}
