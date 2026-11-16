// Regenerates tests/fixtures/diff/* and prints the oracle counts (pixelmatch 8.0.0, as griffy and groundwork-ui use).
// Run from the repo root with a node_modules folder that has pixelmatch and pngjs:
//   NODE_PATH=/home/plafayette/claude_projects/griffy/web/node_modules node scripts/make-diff-fixtures.mjs
import { createRequire } from 'module';
import fs from 'fs';
const require = createRequire(process.env.NODE_PATH + '/x.js');
const { PNG } = require('pngjs');
const pixelmatch = (await import(require.resolve('pixelmatch'))).default;

const W = 64, H = 48;
const out = 'tests/fixtures/diff/';
function make(f) {
  const p = new PNG({ width: W, height: H });
  for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) p.data.set([...f(x, y), 255], (y * W + x) * 4);
  return p;
}
// a: smooth gradient on top, a black-to-white diagonal ramp (anti-aliased edge) below.
const ramp = (x, y) => { const d = x - y - 20; return d < -1 ? 255 : d > 1 ? 0 : Math.round(127.5 - d * 127.5); };
const a = make((x, y) => (y < 24 ? [x * 4, y * 8, 128] : [ramp(x, y), ramp(x, y), ramp(x, y)]));
// b: top gets a recoloured block and +2 noise (under threshold); the bottom edge shifts one pixel (AA change).
const b = make((x, y) => {
  if (y < 24) { const inB = x >= 10 && x < 30 && y >= 4 && y < 14; return inB ? [255, 255, 0] : [x * 4 + 2, y * 8 + 2, 128]; }
  const v = ramp(x - 1, y); return [v, v, v];
});
fs.writeFileSync(out + 'a.png', PNG.sync.write(a));
fs.writeFileSync(out + 'b.png', PNG.sync.write(b));
const d = new PNG({ width: W, height: H });
const n1 = pixelmatch(a.data, b.data, d.data, W, H, { threshold: 0.1, diffColor: [255, 0, 0], alpha: 0.3 });
fs.writeFileSync(out + 'expected-diff.png', PNG.sync.write(d));
const n2 = pixelmatch(a.data, b.data, null, W, H, { threshold: 0.02, diffColor: [255, 0, 0], alpha: 0.3 });
const n3 = pixelmatch(a.data, b.data, null, W, H, { threshold: 0.1, includeAA: true, diffColor: [255, 0, 0], alpha: 0.3 });
// 100x60 white vs the same with a 20x10 black block at (20,5): a known box.
const W2 = 100, H2 = 60;
const mk2 = (blk) => { const p = new PNG({ width: W2, height: H2 }); for (let y = 0; y < H2; y++) for (let x = 0; x < W2; x++) { const v = blk && x >= 20 && x < 40 && y >= 5 && y < 15 ? 0 : 255; p.data.set([v, v, v, 255], (y * W2 + x) * 4); } return p; };
const w = mk2(false), k = mk2(true);
fs.writeFileSync(out + 'plain.png', PNG.sync.write(w));
fs.writeFileSync(out + 'block.png', PNG.sync.write(k));
const n4 = pixelmatch(w.data, k.data, null, W2, H2, { threshold: 0.1, diffColor: [255, 0, 0], alpha: 0.3 });

// Edge-heavy pair: 70x50 (not a multiple of 16, so the last cells are clipped), pixels drawn from a small
// palette of near colours so anti-aliasing detection fires everywhere, with changes forced on all four
// corners and the last row and column. Oracle: counts, the picture, and compare.ts's cluster boxes.
const W3 = 70, H3 = 50;
let seed = 12345;
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 16) % n; };
const palette = [[0, 0, 0], [60, 60, 60], [128, 128, 128], [200, 200, 200], [255, 255, 255], [255, 0, 0], [250, 10, 10]];
const na = new PNG({ width: W3, height: H3 }), nb = new PNG({ width: W3, height: H3 });
for (let y = 0; y < H3; y++) for (let x = 0; x < W3; x++) {
  const base = palette[rnd(palette.length)];
  const edge = x === 0 || y === 0 || x === W3 - 1 || y === H3 - 1;
  const other = rnd(100) < 12 || (edge && rnd(100) < 50) ? palette[rnd(palette.length)] : base;
  na.data.set([...base, 255], (y * W3 + x) * 4);
  nb.data.set([...other, 255], (y * W3 + x) * 4);
}
fs.writeFileSync(out + 'noise-a.png', PNG.sync.write(na));
fs.writeFileSync(out + 'noise-b.png', PNG.sync.write(nb));
const nd = new PNG({ width: W3, height: H3 });
const opts = (o) => ({ diffColor: [255, 0, 0], alpha: 0.3, ...o });
const noise = {
  t010: pixelmatch(na.data, nb.data, nd.data, W3, H3, opts({ threshold: 0.1 })),
  t003: pixelmatch(na.data, nb.data, null, W3, H3, opts({ threshold: 0.03 })),
  t010_includeAA: pixelmatch(na.data, nb.data, null, W3, H3, opts({ threshold: 0.1, includeAA: true })),
};
fs.writeFileSync(out + 'noise-expected.png', PNG.sync.write(nd));
// cluster(), copied from griffy/web/e2e/visual/compare.ts (CELL = 16)
const CELL = 16;
function cluster(diff, w, h) {
  const cw = Math.ceil(w / CELL), ch = Math.ceil(h / CELL);
  const count = new Uint32Array(cw * ch);
  const isDiff = (i) => diff.data[i] === 255 && diff.data[i + 1] === 0 && diff.data[i + 2] === 0;
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) if (isDiff((y * w + x) * 4)) count[Math.floor(y / CELL) * cw + Math.floor(x / CELL)]++;
  const seen = new Uint8Array(cw * ch), boxes = [];
  for (let c0 = 0; c0 < count.length; c0++) {
    if (!count[c0] || seen[c0]) continue;
    const stack = [c0]; seen[c0] = 1;
    let x0 = cw, y0 = ch, x1 = 0, y1 = 0, pixels = 0;
    while (stack.length) {
      const c = stack.pop(), cx = c % cw, cy = Math.floor(c / cw);
      pixels += count[c];
      x0 = Math.min(x0, cx); x1 = Math.max(x1, cx); y0 = Math.min(y0, cy); y1 = Math.max(y1, cy);
      for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++) {
        const nx = cx + dx, ny = cy + dy;
        if (nx < 0 || ny < 0 || nx >= cw || ny >= ch) continue;
        const n = ny * cw + nx;
        if (count[n] && !seen[n]) { seen[n] = 1; stack.push(n); }
      }
    }
    boxes.push({ x: x0 * CELL, y: y0 * CELL, w: Math.min(w, (x1 + 1) * CELL) - x0 * CELL, h: Math.min(h, (y1 + 1) * CELL) - y0 * CELL, pixels });
  }
  return boxes.sort((a, b) => b.pixels - a.pixels);
}
noise.boxes = cluster(nd, W3, H3).map((b) => [b.x, b.y, b.w, b.h, b.pixels]);
console.log(JSON.stringify({ t010: n1, t002: n2, t010_includeAA: n3, block: n4, noise }));
