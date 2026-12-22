import { randomBytes } from "./support/inputs.ts";
import { bitsToDouble, ilogb } from "./support/binary.ts";

function classify(bits: bigint): number {
    const value = bitsToDouble(bits);
    const magnitude = Math.abs(value);
    const kind = value === 0 ? 0 : magnitude < 2 ** -1022 ? 1 :
        Number.isFinite(value) ? 2 : magnitude === Infinity ? 3 : 4;
    const exponent = kind === 1 || kind === 2 ? ilogb(value) + 1074 : 0;
    return (kind << 16) | (exponent << 1) | Number(bits >> 63n);
}

function run(data: DataView, start: number): number {
    let result = 2166136261;
    for (let i = start; i + 8 <= data.byteLength; i += 8) {
        result = Math.imul(result ^ classify(data.getBigUint64(i, true)), 16777619);
    }
    return result >>> 0;
}

if (classify(0n) !== 0 || classify(0x8000000000000000n) !== 1 ||
    classify(1n) !== 0x10000 || classify(0x8000000000000002n) !== 0x10003 ||
    classify(0x3ff0000000000000n) !== 0x20864 ||
    classify(0x7ff0000000000000n) !== 0x30000 ||
    classify(0xfff8000000000000n) !== 0x40001) {
    throw new Error("Incorrect IEEE 754 classification");
}

const bytes = randomBytes(4127, 0x7ac963d1);
const data = new DataView(bytes.buffer);
let checksum = 0;
for (let rep = 0; rep < 96; rep++) checksum += run(data, rep & 31);
console.log(checksum);
