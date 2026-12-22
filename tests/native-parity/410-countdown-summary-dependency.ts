import { randomBytes } from "./support/inputs.ts";
import { sharedCopy, startWorkers } from "./support/parallel.ts";

function expectedPeak(lane: number, repetition: number): number {
    return 140 + lane * 23 + repetition * (lane + 3);
}

async function run(data: Int32Array, repetition: number): Promise<number> {
    const control = new SharedArrayBuffer(16);
    const state = new Int32Array(control);
    state[3] = 3;
    const workers = startWorkers("peaks", 3, data, control);
    for (;;) {
        const remaining = Atomics.load(state, 3);
        if (remaining === 0) break;
        if (Atomics.wait(state, 3, remaining, 30_000) === "timed-out") {
            await workers;
            throw new Error("The countdown did not reach zero");
        }
    }
    for (let lane = 0; lane < 3; lane++) {
        if (state[lane] !== expectedPeak(lane, repetition)) {
            await workers;
            throw new Error("The published peak differs from the planted maximum");
        }
    }
    let checksum = 0;
    for (let i = 768; i < data.length; i++) checksum += (i - 767) * Math.abs(data[i] - state[i % 3]);
    await workers;
    return checksum;
}

async function main(): Promise<void> {
    const data = sharedCopy(randomBytes(1024, 294790));
    for (let i = 0; i < 768; i++) data[i] = (data[i] & 127) ^ (i >>> 2);
    let checksum = 0;
    for (let rep = 0; rep < 4; rep++) {
        for (let lane = 0; lane < 3; lane++) {
            const index = lane * 256 + 37 + rep * 51;
            data[index] = expectedPeak(lane, rep) ^ (index >>> 2);
        }
        checksum += await run(data, rep);
        for (let lane = 0; lane < 3; lane++) {
            const index = lane * 256 + 37 + rep * 51;
            data[index] = index >>> 2;
        }
    }
    console.log(checksum);
}

await main();
