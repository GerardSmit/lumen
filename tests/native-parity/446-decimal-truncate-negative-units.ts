import { sumPairs } from "./support/inputs.ts";

function run(a: number, b: number): bigint {
    // Truncating the negative quotient and negating it is integer division of the magnitude.
    return BigInt(a) / (1000n * BigInt(b % 17 + 1));
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
