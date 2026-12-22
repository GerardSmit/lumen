import { sumPairs } from "./support/inputs.ts";

function run(a: number, b: number): bigint {
    const total = BigInt(a);
    const installments = BigInt(b % 23 + 2);
    const regular = total / installments;
    const final = total - regular * (installments - 1n);
    return regular + 3n * final;
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
