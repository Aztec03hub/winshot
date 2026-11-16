// Seeded random 33x29 pair for the pixelmatch parity test (odd size: no cell or edge lines up).
// Writes tests/fixtures/diff/random-{a,b,expected}.png and prints node's pixelmatch 8.0.0 counts and the
// compare.ts cluster boxes. Run from the repo root:
//   NODE_PATH=/home/plafayette/claude_projects/griffy/web/node_modules node scripts/make-random-diff-fixture.mjs
import { createRequire } from 'module';
import fs from 'fs';
const require = createRequire(process.env.NODE_PATH + '/x.js');
const { PNG } = require('pngjs');
const pixelmatch = (await import(require.resolve('pixelmatch'))).default;

const W = 33, H = 29, CELL = 16;
let s = 12345; // mulberry32
const rnd = () => { s = (s + 0x6d2b79f5) | 0; let t = Math.imul(s ^ (s >>> 15), 1 | s); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
// a: blocky random field (4x3 px patches of 5 grey levels) with 1 px blur, so there are hard edges and soft ramps
const levels = [0, 60, 128, 200, 255];
const patch = Array.from({ length: Math.ceil(W / 4) * Math.ceil(H / 3) }, () => levels[Math.floor(rnd() * levels.length)]);
const at = (x, y) => patch[Math.floor(y / 3) * Math.ceil(W / 4) + Math.floor(x / 4)];
const clamp = (x, lo, hi) => Math.max(lo, Math.min(hi, x));
const a = new PNG({ width: W, height: H });
const b = new PNG({ width: W, height: H });
for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) {
  const g = Math.round((at(x, y) * 2 + at(clamp(x + 1, 0, W - 1), y) + at(x, clamp(y + 1, 0, H - 1))) / 4);
  const px = [g, clamp(g + 9, 0, 255), clamp(g - 9, 0, 255)];
  a.data.set([...px, 255], (y * W + x) * 4);
  // b: the same field shifted 1 px right (edges move: AA candidates), plus ~10% pixels nudged by up to +/-60
  const g2 = Math.round((at(clamp(x - 1, 0, W - 1), y) * 2 + at(x, y) + at(clamp(x - 1, 0, W - 1), clamp(y + 1, 0, H - 1))) / 4);
  let q = [g2, clamp(g2 + 9, 0, 255), clamp(g2 - 9, 0, 255)];
  if (rnd() < 0.1) q = q.map((v) => clamp(v + Math.floor(rnd() * 121) - 60, 0, 255));
  b.data.set([...q, 255], (y * W + x) * 4);
}
const d = new PNG({ width: W, height: H });
const opt = (threshold, extra = {}) => ({ threshold, diffColor: [255, 0, 0], alpha: 0.3, ...extra });
const n = pixelmatch(a.data, b.data, d.data, W, H, opt(0.1));
const out = 'tests/fixtures/diff/random-';
fs.writeFileSync(out + 'a.png', PNG.sync.write(a));
fs.writeFileSync(out + 'b.png', PNG.sync.write(b));
fs.writeFileSync(out + 'expected.png', PNG.sync.write(d));
// compare.ts cluster, verbatim
const cw = Math.ceil(W / CELL), ch = Math.ceil(H / CELL);
const count = new Uint32Array(cw * ch);
for (let y = 0; y < H; y++) for (let x = 0; x < W; x++) { const i = (y * W + x) * 4; if (d.data[i] === 255 && d.data[i + 1] === 0 && d.data[i + 2] === 0) count[Math.floor(y / CELL) * cw + Math.floor(x / CELL)]++; }
console.log(JSON.stringify({ t010: n, t000: pixelmatch(a.data, b.data, null, W, H, opt(0)), t050: pixelmatch(a.data, b.data, null, W, H, opt(0.5)), includeAA: pixelmatch(a.data, b.data, null, W, H, opt(0.1, { includeAA: true })), cellCounts: [...count] }));
