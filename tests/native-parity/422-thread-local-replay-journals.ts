import { repeatParallel, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const stride = 513;
    const control = new SharedArrayBuffer(4 * stride * 4);
    await startWorkers("journal", 4, data, control);
    const state = new Int32Array(control);
    const merged: [number, number][] = [];
    for (let lane = 0; lane < 4; lane++) {
        const base = lane * stride;
        for (let i = 0; i < state[base]; i++) merged.push([state[base + 1 + 2 * i], state[base + 2 + 2 * i]]);
    }
    merged.sort((a, b) => a[0] - b[0]);
    let checksum = 0;
    let previous = 0;
    for (const [index, code] of merged) {
        checksum += (index + 1) * (code ^ previous);
        previous = code;
    }
    return checksum;
}

console.log(await repeatParallel(303418, run));
