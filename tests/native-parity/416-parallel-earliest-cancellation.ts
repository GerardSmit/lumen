import { randomBytes } from "./support/inputs.ts";
import { sharedCopy, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(4);
    const state = new Int32Array(control);
    state[0] = data.length;
    await startWorkers("earliest", 4, data, control);
    const earliest = state[0];
    return earliest === data.length ? 0 : (earliest + 1) * (data[earliest] + 1);
}

const data = sharedCopy(randomBytes(1024, 299104));
for (let i = 0; i < data.length; i++) data[i] %= 255;
let checksum = 0;
for (let rep = 0; rep < 4; rep++) {
    const early = 17 + 173 * rep;
    const late = 1012 - 33 * rep;
    const originalEarly = data[early];
    const originalLate = data[late];
    if (rep !== 0) data[early] = data[late] = 255;
    checksum += await run(data);
    data[early] = originalEarly;
    data[late] = originalLate;
}
console.log(checksum);
