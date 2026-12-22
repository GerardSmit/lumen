import { sumPairs } from "./support/inputs.ts";

function run(a: number, b: number): bigint {
    const first = BigInt(a & 65535);
    const second = BigInt(b & 65535);
    const count1 = BigInt((a >>> 24) + 1);
    const count2 = BigInt((b >>> 24) + 1);
    return (first * count1 + second * count2) / (count1 + count2);
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
