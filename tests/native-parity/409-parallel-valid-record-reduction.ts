import { randomBytes } from "./support/inputs.ts";
import { sharedCopy, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<bigint> {
    const control = new SharedArrayBuffer(8);
    await startWorkers("reduce", 4, data, control);
    return Atomics.load(new BigInt64Array(control), 0);
}

async function main(): Promise<void> {
    const data = sharedCopy(randomBytes(1024, 294071));
    let checksum = 0n;
    for (let rep = 0; rep < 4; rep++) {
        data[rep * 3] ^= rep + 1;
        checksum += await run(data);
    }
    console.log(checksum.toString());
}

await main();
