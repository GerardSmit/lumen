import { repeatParallel, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(16 + 4 * 8);
    const state = new Int32Array(control, 0, 4);
    const observations = new BigInt64Array(control, 16, 4);
    state[1] = state[2] = 100000;
    let result = 0n;
    let transferred = 0;
    for (let begin = 0; begin < data.length; begin += 256) {
        const end = Math.min(begin + 256, data.length);
        if (state[1] !== 100000 - transferred || state[2] !== 100000 + transferred) {
            throw new Error("The phase started with inconsistent balances");
        }
        state[3] = begin;
        await startWorkers("balances", 4, data, control);
        for (let i = begin; i < end; i++) if ((data[i] & 7) === 0) transferred += data[i];
        if (state[1] !== 100000 - transferred || state[2] !== 100000 + transferred) {
            throw new Error("The post-transfer balances differ from the phase totals");
        }
        for (const observation of observations) result += observation;
        result += BigInt(begin + 1) * BigInt(3 * state[1] + state[2]);
    }
    return Number(result);
}

console.log(await repeatParallel(300542, run));
