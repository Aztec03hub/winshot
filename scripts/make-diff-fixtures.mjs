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
console.log(JSON.stringify({ t010: n1, t002: n2, t010_includeAA: n3, block: n4 }));
