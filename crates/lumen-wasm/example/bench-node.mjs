// JIT on vs off under Node for the wasm build (see ../build.sh; build with
// `LUMEN_WASM_FEATURES=shared-loop,gdscript ./build.sh node`):
//   node bench-node.mjs [pkg-node-dir] [--log]
// Runs each benchmark on the legacy JS engine (its own tiers), JS on the shared lumen-vm loop and,
// when built in, GDScript on lumen-vm; checks results agree between the tiers and that the JIT
// instantiated wasm modules.

import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const pkg = resolve(args.find((a) => !a.startsWith('--')) || join(here, 'pkg-node'));
const w = createRequire(import.meta.url)(join(pkg, 'lumen_wasm.js'));
if (args.includes('--log') && w.enableVmJitLog) w.enableVmJitLog();

const js = {
  fib: `function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(27)`,
  loop: `(function () { let s = 0; for (let i = 0; i < 20000000; i++) { s = (s + i * i) % 1000003; } return s; })()`,
  array: `(function () { const a = []; for (let i = 0; i < 100000; i++) a.push(i * 0.5);
    let s = 0; for (let k = 0; k < 100; k++) for (let i = 0; i < a.length; i++) s += a[i]; return s; })()`,
};

const gd = {
  fib: `func fib(n):
\tif n < 2:
\t\treturn n
\treturn fib(n - 1) + fib(n - 2)

func test():
\tprint(fib(27))
`,
  loop: `func test():
\tvar s = 0
\tfor i in range(20000000):
\t\ts = (s + i * i) % 1000003
\tprint(s)
`,
  array: `func test():
\tvar a = []
\tfor i in range(100000):
\t\ta.append(i * 0.5)
\tvar s = 0.0
\tfor k in range(100):
\t\tfor i in range(a.size()):
\t\t\ts += a[i]
\tprint(s)
`,
};

function time(f) {
  const t = performance.now();
  const r = f();
  return [performance.now() - t, r];
}

const rows = [];
let bad = 0;
function row(engine, name, off, on) {
  const same = off[1] === on[1];
  if (!same) bad++;
  rows.push({ engine, bench: name, 'off ms': off[0].toFixed(0), 'on ms': on[0].toFixed(0),
    speedup: (off[0] / on[0]).toFixed(2) + 'x', modules: on[2], result: same ? String(on[1]).slice(0, 24) : `MISMATCH ${off[1]} / ${on[1]}` });
}

function jsRun(src, jit) {
  const s = new w.Session();
  s.setJit(jit);
  const before = w.jitStats().modules;
  const [ms, r] = time(() => s.eval(src));
  if (!r.ok) throw new Error(r.error);
  return [ms, r.value, w.jitStats().modules - before];
}

for (const [name, src] of Object.entries(js)) {
  w.setVmJit('off');
  row('js (legacy loop)', name, jsRun(src, false), jsRun(src, true));
}

if (w.setJsSharedLoop) {
  w.setJsSharedLoop(true);
  for (const [name, src] of Object.entries(js)) {
    w.setVmJit('off');
    const off = jsRun(src, false);
    w.setVmJit('on');
    row('js (shared loop)', name, off, jsRun(src, false));
  }
  w.setJsSharedLoop(false);
}

if (w.GdSession) {
  const gdRun = (src) => {
    const before = w.jitStats().modules;
    const [ms, r] = time(() => new w.GdSession().run(src));
    if (!r.ok) throw new Error(r.error + '\n' + r.output);
    return [ms, r.output.trim(), w.jitStats().modules - before];
  };
  for (const [name, src] of Object.entries(gd)) {
    w.setVmJit('off');
    const off = gdRun(src);
    w.setVmJit('on');
    row('gdscript', name, off, gdRun(src));
  }
}
w.setVmJit('default');

console.table(rows);
const st = w.jitStats();
console.log(`jit: ${st.modules} modules instantiated, ${st.failures} failed${st.lastError ? ` (last: ${st.lastError})` : ''}`);
if (bad) {
  console.log(`bench: ${bad} result mismatches`);
  process.exitCode = 1;
}
