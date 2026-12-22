import { readSync, writeFileSync } from "node:fs";
import { withFile, withTemporaryFile } from "./support/file.ts";
import { randomBytes, weightedByteSum } from "./support/inputs.ts";

function run(data: Uint8Array, start: number): number {
    return withTemporaryFile(path => {
        writeFileSync(path, data);
        return withFile(path, "r", fd => {
            const block = new Uint8Array(47);
            let result = 0;
            for (let i = 0; i < 43; i++) {
                const offset = (start + i * 313) % (data.length - block.length);
                if (readSync(fd, block, 0, block.length, offset) !== block.length) {
                    throw new Error("Incomplete stripe");
                }
                result += weightedByteSum(block) * (i + 1);
            }
            return result;
        });
    });
}

const data = randomBytes(2211, 0x9d034719);
let checksum = 0;
for (let i = 0; i < 12; i++) checksum += run(data, i & 31);
console.log(checksum);
