import { readFileSync } from "node:fs";
import { arrayEqual } from "./support/binary.ts";
import { withFile, withTemporaryFile, writeAll } from "./support/file.ts";
import { randomBytes } from "./support/inputs.ts";

const prefixLength = 17;
const lengths = [256, 257, 258, 4096];

function append(path: string, data: Uint8Array): void {
    withFile(path, "a", fd => {
        const buffer = new Uint8Array(257);
        let count = 0;
        for (const byte of data) {
            buffer[count++] = byte;
            if (count === buffer.length) {
                writeAll(fd, buffer, null);
                count = 0;
            }
        }
        writeAll(fd, buffer.subarray(0, count), null);
    });
}

function run(expected: Uint8Array, first: number, second: number): number {
    return withTemporaryFile(path => {
        withFile(path, "w", fd => writeAll(fd, expected.subarray(0, prefixLength), null));
        append(path, expected.subarray(prefixLength, prefixLength + first));
        append(path, expected.subarray(prefixLength + first, prefixLength + first + second));
        const written = readFileSync(path);
        if (!arrayEqual(written, expected)) throw new Error("The appended data differs from the original");
        let hash = Math.imul(2166136261 ^ written.length, 16777619);
        for (const byte of written) hash = Math.imul(hash ^ byte, 16777619);
        return hash >>> 0;
    });
}

const data = randomBytes(8192, 0x9d034719);
let checksum = 0;
for (let i = 0; i < 12; i++) {
    const first = lengths[i % lengths.length];
    const second = lengths[(i + 1) % lengths.length];
    checksum += run(data.subarray(i * 13, i * 13 + prefixLength + first + second), first, second);
}
console.log(checksum);
