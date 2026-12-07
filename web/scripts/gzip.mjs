// Precompress the build: pxd serves `x.gz` for `x` when the browser accepts gzip, so the PDU never
// compresses anything itself.
import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { gzipSync, constants } from 'node:zlib';

const root = process.argv[2] ?? 'dist';
let total = 0, gz = 0;
function walk(dir) {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) { walk(p); continue; }
    if (!/\.(html|js|css|svg|json|webmanifest|ico)$/.test(name)) continue;
    const data = readFileSync(p);
    const z = gzipSync(data, { level: constants.Z_BEST_COMPRESSION });
    writeFileSync(p + '.gz', z);
    total += data.length; gz += z.length;
  }
}
walk(root);
console.log(`gzip: ${total} -> ${gz} bytes`);
