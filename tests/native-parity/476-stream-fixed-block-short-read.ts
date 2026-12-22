import { randomBytes } from "./support/inputs.ts";
import { MemoryStream } from "./support/memory.ts";

class CappedStream extends MemoryStream {
    private readonly limit: number;

    constructor(data: Uint8Array, start: number, count: number, limit: number) {
        super(data, start, count, false);
        this.limit = limit;
    }

    override Read(buffer: Uint8Array): number {
        return super.Read(buffer.subarray(0, Math.min(buffer.length, this.limit)));
    }

    readAtLeast(buffer: Uint8Array, minimum: number): number {
        let total = 0;
        while (total < minimum) {
            const n = this.Read(buffer.subarray(total));
            if (n === 0) break;
            total += n;
        }
        return total;
    }
}

function run(data: Uint8Array, start: number, count: number, limit: number): number {
    const stream = new CappedStream(data, start, count, limit);
    const block = new Uint8Array(31);
    let result = 2166136261;
    for (;;) {
        const read = stream.readAtLeast(block, block.length);
        result = Math.imul(result ^ read, 16777619);
        for (const value of block.subarray(0, read)) result = Math.imul(result ^ value, 16777619);
        if (read < block.length) return result >>> 0;
    }
}

const data = randomBytes(2211, 0x9d034719);
for (const length of [30, 31, 32, 62]) {
    if (run(data, 0, length, 7) !== run(data, 0, length, 31)) throw new Error("Short read changed the block checksum");
}
const limits = [1, 7, 13];
let checksum = 0;
for (let i = 0; i < 64; i++) {
    const start = i & 31;
    checksum += run(data, start, data.length - start, limits[i % limits.length]);
}
console.log(checksum);
