import { repeatParallel, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    // The source constrains keys to 0 through 31, allowing atomic slots for each key.
    const control = new SharedArrayBuffer(32 * 4);
    await startWorkers("counters", 4, data, control);
    const counts = new Int32Array(control);
    let checksum = 0;
    for (let key = 0; key < counts.length; key++) checksum += (key + 1) * counts[key];
    return checksum;
}

console.log(await repeatParallel(297666, run));
