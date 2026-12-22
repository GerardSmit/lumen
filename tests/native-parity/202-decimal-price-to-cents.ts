import { randomBytes } from "./support/inputs.ts";

function run(data: Uint8Array, start: number): number {
    let sum = 0;
    for (let i = start; i + 3 <= data.length; i += 3) {
        const netCents = data[i] | (data[i + 1] << 8);
        const ratePercent = data[i + 2] & 31;
        // The numerator is in hundredths of a cent and is always nonnegative.
        sum += Math.trunc((netCents * (100 + ratePercent) + 50) / 100);
    }
    return sum;
}

const data = randomBytes(4127, 0x7ac963d1);
let checksum = 0;
for (let rep = 0; rep < 96; rep++) checksum += run(data, rep & 31);
console.log(checksum);
