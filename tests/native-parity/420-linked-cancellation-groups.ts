import { randomBytes } from "./support/inputs.ts";

function run(data: Uint8Array): number {
    let checksum = 0;
    for (let offset = 0; offset < data.length; offset += 16) {
        const primary = new AbortController();
        const secondary = new AbortController();
        const linked = AbortSignal.any([primary.signal, secondary.signal]);
        for (let i = offset; i < offset + 16; i++) {
            const signal = data[i] & 15;
            if (signal === 1) primary.abort();
            if (signal === 2) secondary.abort();
            if (!linked.aborted) checksum += (i + 1) * (1 + data[i]);
            else if (primary.signal.aborted && secondary.signal.aborted) checksum -= i + 1;
        }
    }
    return checksum;
}

const data = randomBytes(1024, 301980);
let checksum = 0;
for (let rep = 0; rep < 4; rep++) {
    data[rep * 3] ^= rep + 1;
    checksum += run(data);
}
console.log(checksum);
