import { consumeSignal, repeatParallel, signal, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(16);
    const state = new Int32Array(control);
    const worker = startWorkers("mailbox", 1, data, control);
    let checksum = 0;
    for (let i = 0; i < data.length; i++) {
        state[2] = data[i] + state[3];
        signal(state, 0);
        consumeSignal(state, 1);
        checksum += (i + 1) * state[3];
    }
    await worker;
    return checksum;
}

console.log(await repeatParallel(304137, run));
