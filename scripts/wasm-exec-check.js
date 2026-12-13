// Runs the wasm modules `cargo test -p lumen-codegen --lib wasm_modules_for_differential_execution`
// writes (with LUMEN_WASM_EXEC_DIR=<dir>) and compares them with the IR interpreter's results:
//   node scripts/wasm-exec-check.js <dir>
const fs = require('fs'), path = require('path');
const dir = process.argv[2];
let bad = 0, n = 0, locals = 0;
for (const f of fs.readdirSync(dir).filter(f => f.endsWith('.wasm'))) {
  const bytes = fs.readFileSync(path.join(dir, f));
  const mod = new WebAssembly.Module(bytes);
  const inst = new WebAssembly.Instance(mod, { env: { memory: new WebAssembly.Memory({ initial: 0 }), table: new WebAssembly.Table({ initial: 0, element: 'anyfunc' }) } });
  const lines = fs.readFileSync(path.join(dir, f.replace('.wasm', '.txt')), 'utf8').trim().split('\n');
  const buf = new DataView(new ArrayBuffer(8));
  for (const l of lines) {
    const [a, xbits, want] = l.split(' ');
    buf.setBigUint64(0, BigInt(xbits), true);
    const x = buf.getFloat64(0, true);
    const got = inst.exports.f0(BigInt(a), x);
    n++;
    if (got !== BigInt(want)) { bad++; if (bad < 10) console.log(`${f}: (${a}, ${x}) got ${got} want ${want}`); }
  }
}
console.log(`${n} runs, ${bad} mismatches`);

