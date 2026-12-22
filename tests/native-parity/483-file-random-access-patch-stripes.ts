import { readFileSync } from "node:fs";
import { withFile, withTemporaryFile, writeAll } from "./support/file.ts";
import { randomBytes, weightedByteSum } from "./support/inputs.ts";

function run(data: Uint8Array, start: number): number {
    return withTemporaryFile(path => {
        withFile(path, "w", fd => {
            writeAll(fd, data, 0);
            const stripe = data.subarray(data.length - 13);
            for (let i = start; i + stripe.length <= data.length; i += 67) writeAll(fd, stripe, i);
        });
        return weightedByteSum(readFileSync(path));
    });
}

const data = randomBytes(2211, 0x9d034719);
let checksum = 0;
for (let i = 0; i < 12; i++) checksum += run(data, i & 31);
console.log(checksum);
