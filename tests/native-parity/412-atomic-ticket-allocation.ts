import { randomBytes } from "./support/inputs.ts";
import { sharedCopy, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer((data.length + 1) * 4);
    const state = new Int32Array(control);
    state[0] = -1;
    await startWorkers("tickets", 4, data, control);
    const seen = new Uint8Array(data.length);
    let checksum = 0;
    for (const owner of state.subarray(1)) {
        if (owner === 0 || seen[owner - 1]) return -1;
        seen[owner - 1] = 1;
        checksum += owner * (1 + data[owner - 1]);
    }
    return checksum;
}

async function main(): Promise<void> {
    const data = sharedCopy(randomBytes(1024, 296228));
    let checksum = 0;
    for (let rep = 0; rep < 4; rep++) {
        data[rep * 3] ^= rep + 1;
        checksum += await run(data);
    }
    console.log(checksum);
}

await main();
