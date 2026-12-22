import { awaitChange, repeatParallel, signal, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer((4 + 32) * 4);
    const state = new Int32Array(control);
    const worker = startWorkers("handoff", 1, data, control);
    for (let written = 0; written < data.length; written++) {
        for (;;) {
            const read = Atomics.load(state, 1);
            if (written - read < 32) break;
            awaitChange(state, 1, read);
        }
        state[4 + (written & 31)] = data[written] ^ 173;
        Atomics.store(state, 0, written + 1);
        Atomics.notify(state, 0);
    }
    signal(state, 2);
    await worker;
    return state[3];
}

console.log(await repeatParallel(296947, run));
