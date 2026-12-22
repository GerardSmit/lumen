// JIT on vs off under Node for the wasm build (see ../build.sh; build with
// `LUMEN_WASM_FEATURES=gdscript,luau,python ./build.sh node`):
//   node bench-node.mjs [pkg-node-dir] [--log] [--traces] [--aot=DIR]
// Runs each benchmark with the lumen-vm JIT off and on for JS and, when built in, GDScript, Luau
// and Python; checks results agree between the tiers and that the JIT instantiated wasm modules.
// `--aot=DIR` adds the same programs compiled ahead of time. Make DIR first (see docs/llvm.md):
//   node bench-node.mjs --write-kernels=DIR
//   python ../../../examples/console-gc/wasm.py DIR/*.{js,gd,luau,py} --out DIR

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const option = (name) => args.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3);

// A script and the expression whose value is its result.
const js = {
  fib: [`function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }`, `fib(27)`],
  loop: [``, `(function () { let s = 0; for (let i = 0; i < 20000000; i++) { s = (s + i * i) % 1000003; } return s; })()`],
  array: [``, `(function () { const a = []; for (let i = 0; i < 100000; i++) a.push(i * 0.5);
    let s = 0; for (let k = 0; k < 100; k++) for (let i = 0; i < a.length; i++) s += a[i]; return s; })()`],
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

const luau = {
  fib: `local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end print(fib(27))`,
  loop: `local s = 0 for i = 0, 20000000 - 1 do s = (s + i * i) % 1000003 end print(s)`,
  array: `local a = {} for i = 0, 100000 - 1 do a[#a + 1] = i * 0.5 end
local s = 0 for k = 1, 100 do for i = 1, #a do s += a[i] end end print(s)`,
};

const py = {
  fib: `def fib(n):\n    return n if n < 2 else fib(n - 1) + fib(n - 2)\nprint(fib(27))\n`,
  loop: `def f():\n    s = 0\n    for i in range(20000000):\n        s = (s + i * i) % 1000003\n    return s\nprint(f())\n`,
  array: `def f():\n    a = []\n    for i in range(100000):\n        a.append(i * 0.5)\n    s = 0.0\n    for k in range(100):\n        for i in range(len(a)):\n            s += a[i]\n    return s\nprint(f())\n`,
};

const kernels = option('write-kernels');
if (kernels) {
  mkdirSync(kernels, { recursive: true });
  const write = (name, text) => writeFileSync(join(kernels, name), text);
  for (const [name, [script, result]] of Object.entries(js)) write(`js-${name}.js`, `${script}\nconsole.log(${result});\n`);
  for (const [name, text] of Object.entries(gd)) write(`gdscript-${name}.gd`, text);
  for (const [name, text] of Object.entries(luau)) write(`luau-${name}.luau`, text);
  for (const [name, text] of Object.entries(py)) write(`python-${name}.py`, text);
  process.exit();
}

const mode = args.includes('--traces') ? 'traces' : 'on';
const pkg = resolve(args.find((a) => !a.startsWith('--')) || join(here, 'pkg-node'));
const w = createRequire(import.meta.url)(join(pkg, 'lumen_wasm.js'));
if (!w.setVmJit || !w.jitStats) {
  throw new Error("The tier comparison needs a lumen-wasm build with the jit feature.");
}
if (args.includes('--log') && w.enableVmJitLog) w.enableVmJitLog();

const aot = option('aot');
const { load } = aot ? await import('../../../examples/console-gc/programs/wasm.mjs') : {};

function time(f) {
  const t = performance.now();
  const r = f();
  return [performance.now() - t, r];
}

const rows = [];
let bad = 0;
async function row(engine, name, off, on) {
  const ahead = aot && await aotRun(`${engine}-${name}`);
  const same = off[1] === on[1] && (!ahead || ahead[1] === String(on[1]));
  if (!same) bad++;
  rows.push({ engine, bench: name, 'off ms': off[0].toFixed(0), 'on ms': on[0].toFixed(0),
    speedup: (off[0] / on[0]).toFixed(2) + 'x',
    ...(ahead && { 'aot ms': ahead[0].toFixed(0), 'aot speedup': (off[0] / ahead[0]).toFixed(2) + 'x' }), modules: on[2],
    result: same ? String(on[1]).slice(0, 24) : `MISMATCH ${off[1]} / ${on[1]}${ahead ? ` / ${ahead[1]}` : ''}` });
}

async function aotRun(name) {
  const path = join(resolve(aot), `${name}.wasm`);
  if (!existsSync(path)) return undefined;
  let text = '';
  const decoder = new TextDecoder();
  const run = await load(readFileSync(path), (_, bytes) => { text += decoder.decode(bytes, { stream: true }); });
  const [ms, status] = time(run);
  return [ms, status === 0 ? text.trim() : `status ${status}: ${text}`];
}

function jsRun(src) {
  const s = new w.Session();
  const before = w.jitStats().modules;
  const [ms, r] = time(() => s.eval(src));
  if (!r.ok) throw new Error(r.error);
  return [ms, r.value, w.jitStats().modules - before];
}

for (const [name, kernel] of Object.entries(js)) {
  const src = kernel.join(' ');
  w.setVmJit('off');
  const off = jsRun(src);
  w.setVmJit(mode);
  await row('js', name, off, jsRun(src));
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
    w.setVmJit(mode);
    await row('gdscript', name, off, gdRun(src));
  }
}

for (const [engine, Session, benches] of [['luau', w.LuauSession, luau], ['python', w.PySession, py]]) {
  if (!Session) continue;
  const run = (src) => {
    const before = w.jitStats().modules;
    const [ms, r] = time(() => new Session().run(src));
    if (!r.ok) throw new Error(r.error + '\n' + r.output);
    return [ms, r.output.trim(), w.jitStats().modules - before];
  };
  for (const [name, src] of Object.entries(benches)) {
    w.setVmJit('off');
    const off = run(src);
    w.setVmJit(mode);
    await row(engine, name, off, run(src));
  }
}
w.setVmJit('default');

console.log(`VM mode: ${mode}`);
console.table(rows);
const st = w.jitStats();
console.log(`jit: ${st.modules} modules instantiated, ${st.failures} failed${st.lastError ? ` (last: ${st.lastError})` : ''}`);
if (bad) {
  console.log(`bench: ${bad} result mismatches`);
  process.exitCode = 1;
}
