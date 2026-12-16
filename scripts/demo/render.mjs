import { createCanvas } from '@napi-rs/canvas';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';
import { canvas } from './drawing.mjs';
import { scenes } from './scenes.mjs';

process.chdir(fileURLToPath(new URL('.', import.meta.url)));
const target = '../../target/demo';
const output = '../../docs/perch-demo-small.webp';
const width = 896,
  height = 504,
  fps = 20;
// Lower this if new motion takes the WebP over 5 MB.
const motionQuality = 13;

let duration = 0;
const keys = new Set([0]);
const timeline = scenes.map(({ draw, duration: length, enter, keys: times = [] }) => {
  const start = duration;
  duration += length;
  for (const time of times) keys.add(Math.round((start + time) * fps));
  return { draw, start, enter, length };
});

function drawFrame(time) {
  // An entrance reveals the new scene over the outgoing one. Both keep
  // animating around the cut, so a scene can start just before local t=0.
  const i = timeline.findLastIndex(
    (scene, index) => index === 0 || time >= scene.start + (scene.enter?.duration ?? 0) / 2
  );
  const current = timeline[i],
    next = timeline[i + 1];
  current.draw(time - current.start);
  next?.enter?.draw(time, next.start, () => next.draw(time - next.start));
}

function preview(args) {
  const times = args.length ? args.map(Number) : timeline.map((scene) => scene.start + scene.length * 0.78);
  const single = times.length === 1;
  const columns = Math.min(times.length, 3);
  const w = single ? width : 480,
    h = (w * height) / width,
    row = h + (single ? 0 : 30);
  const sheet = createCanvas(columns * w, Math.ceil(times.length / columns) * row);
  const ctx = sheet.getContext('2d');
  ctx.imageSmoothingQuality = 'high';
  ctx.fillStyle = '#081a34';
  ctx.fillRect(0, 0, sheet.width, sheet.height);
  ctx.fillStyle = '#fff4d9';
  ctx.font = '500 16px "ibm-plex-mono500-normal"';
  for (const [i, time] of times.entries()) {
    if (!(time >= 0 && time < duration)) throw new Error('Preview times must be in [0, ' + duration + ') seconds');
    const x = (i % columns) * w,
      y = Math.floor(i / columns) * row;
    drawFrame(time);
    ctx.drawImage(canvas, x, y, w, h);
    const scene = timeline.findLast((scene) => scene.start <= time);
    if (!single) ctx.fillText(time.toFixed(2) + 's   ' + scene.draw.name, x + 12, y + h + 21);
  }
  writeFileSync(target + '/preview.png', sheet.toBuffer('image/png'));
  console.log('Wrote target/demo/preview.png');
}

const count = Math.round(duration * fps);
async function* frames() {
  const frame = createCanvas(width, height);
  const ctx = frame.getContext('2d');
  ctx.imageSmoothingQuality = 'high';
  for (let i = 0; i < count; i++) {
    if (i % (fps * 10) === 0) console.log('Rendering ' + i / fps + 's of ' + duration + 's');
    drawFrame(i / fps);
    ctx.drawImage(canvas, 0, 0, width, height);
    yield Buffer.from(frame.data());
  }
}

async function build(dir) {
  const flags = execFileSync('pkg-config', ['--cflags', '--libs', 'libwebpmux', 'libwebpdemux', 'libwebp'], {
    encoding: 'utf8',
  });
  const encoder = dir + '/encode',
    file = dir + '/demo.webp';
  execFileSync(
    process.env.CXX || 'c++',
    ['-O3', '-std=c++17', '-pthread', 'encode.cpp', '-o', encoder, ...flags.trim().split(/\s+/)],
    { stdio: 'inherit' }
  );
  const child = spawn(encoder, [file, width, height, fps, count, motionQuality, ...keys], {
    stdio: ['pipe', 'inherit', 'inherit'],
  });
  const [[code]] = await Promise.all([once(child, 'close'), pipeline(frames(), child.stdin)]);
  if (code !== 0) throw new Error('WebP encoding failed');
  const size = statSync(file).size;
  renameSync(file, output);
  console.log('Wrote ' + output + ' (' + (size / 1e6).toFixed(2) + ' MB)');
  if (size > 5_000_000) console.warn('Over 5 MB. Try lowering motionQuality in render.mjs.');
}

mkdirSync(target, { recursive: true });
if (process.argv[2] === '--preview') {
  preview(process.argv.slice(3));
} else {
  const dir = mkdtempSync(target + '/build-');
  try {
    await build(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
