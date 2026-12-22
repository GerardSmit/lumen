// The embedder of a program compiled to WebAssembly (see ../src/wasm.rs), in a browser or Node:
//   import { load } from './wasm.mjs';
//   const run = await load(bytes, (channel, text) => console.log(text));
//   const status = run();
// Under Node also a command, `node wasm.mjs program.wasm`, whose exit status is that of the
// hosted driver: 0 finished, 1 uncaught error, 77 refused, 70 no context, 134 a trap.

/** Compile `source` (bytes or a WebAssembly.Module). The result runs it in a fresh instance. */
export async function load(source, write) {
  const module = source instanceof WebAssembly.Module ? source : await WebAssembly.compile(source);
  return () => {
    let memory;
    const instance = new WebAssembly.Instance(module, {
      lumen: {
        write: (channel, at, length) => write(channel, new Uint8Array(memory.buffer, at, length)),
        clock: (source) => (source ? Date.now() : performance.now()) / 1000,
      },
    });
    memory = instance.exports.memory;
    return instance.exports.lumen_run();
  };
}

async function command(path) {
  const { readFileSync, writeSync } = await import('node:fs');
  const print = (channel, bytes) => {
    for (let at = 0; at < bytes.length;) at += writeSync(channel === 1 ? 2 : 1, bytes, at);
  };
  try {
    return (await load(readFileSync(path), print))();
  } catch (error) {
    writeSync(2, `${error.stack ?? error}\n`);
    return 134;
  }
}

if (globalThis.process?.argv?.[1]?.endsWith('wasm.mjs')) {
  process.exitCode = await command(process.argv[2]);
}
