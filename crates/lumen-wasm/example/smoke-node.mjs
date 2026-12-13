// Headless smoke test under Node: the wasm runtime built with
//   wasm-bindgen --target nodejs --out-dir pkg-node ...
// (see ../build.sh). The sync-call helper runs as a worker_threads Worker, so this exercises the
// same Atomics bridge the browser uses. Usage: node smoke-node.mjs [pkg-node-dir]

import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { Worker } from 'node:worker_threads';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { runSmoke } from './smoke-runner.js';

const here = dirname(fileURLToPath(import.meta.url));
const pkg = process.argv[2] || join(here, 'pkg-node');
const { RuntimeSession } = createRequire(import.meta.url)(join(pkg, 'lumen_wasm.js'));

// The asset server runs on a thread of its own: the runtime blocks this thread in
// `Atomics.wait` during a sync fs call, so a server here could never answer it.
const server = new Worker(
  `const { createServer } = require('node:http');
  const { readFileSync } = require('node:fs');
  const { join } = require('node:path');
  const { parentPort, workerData } = require('node:worker_threads');
  const s = createServer((req, res) => {
    try {
      res.writeHead(200).end(readFileSync(join(workerData, decodeURIComponent(new URL(req.url, 'http://x').pathname))));
    } catch {
      res.writeHead(404).end();
    }
  });
  s.listen(0, '127.0.0.1', () => parentPort.postMessage(s.address().port));
  parentPort.on('message', () => s.close(() => process.exit(0)));`,
  { eval: true, workerData: join(here, 'assets') },
);
const port = await new Promise((r) => server.once('message', r));
const assetsUrl = `http://127.0.0.1:${port}/`;

const result = await runSmoke({
  RuntimeSession,
  createWorker: (url) => new Worker(url),
  assetsUrl,
  script: readFileSync(join(here, 'smoke-script.js'), 'utf8'),
  expected: JSON.parse(readFileSync(join(here, 'expected.json'), 'utf8')),
});
server.postMessage('close');
for (const l of result.output) console.log(l);
if (result.pass) {
  console.log('smoke: PASS', Object.keys(result.actual).length, 'checks');
} else {
  console.log('smoke: FAIL');
  for (const m of result.mismatches) console.log('  ' + m);
  process.exitCode = 1;
}
