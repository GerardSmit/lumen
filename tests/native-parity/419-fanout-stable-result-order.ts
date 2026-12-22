import { repeatParallel, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(13 * 4);
    await startWorkers("fanout", 4, data, control);
    const state = new Int32Array(control);
    let checksum = 0;
    for (let i = 0; i < 4; i++) checksum += (i * i + 1) * state[1 + i] + (i + 1) * state[9 + i];
    return checksum;
}

console.log(await repeatParallel(301261, run));
