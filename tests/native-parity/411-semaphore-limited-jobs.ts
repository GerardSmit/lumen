import { randomBytes } from "./support/inputs.ts";
import { sharedCopy, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(9 * 4);
    const state = new Int32Array(control);
    state[0] = 2;
    await startWorkers("semaphore", 4, data, control);
    if (state[2] !== 0 || state[4] !== 2) throw new Error("The permit limit was not enforced");
    let result = 0;
    for (let lane = 0; lane < 4; lane++) result += state[5 + lane];
    return result;
}

async function main(): Promise<void> {
    const data = sharedCopy(randomBytes(1024, 295509));
    let checksum = 0;
    for (let rep = 0; rep < 4; rep++) {
        data[rep * 3] ^= rep + 1;
        checksum += await run(data);
    }
    console.log(checksum);
}

await main();
