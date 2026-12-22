import { sumPairs } from "./support/inputs.ts";

class Overflow extends Error {}

function run(a: number, b: number): bigint {
    try {
        const product = a * (b % 8 + 1);
        if (product > 0xFFFFFFFF) throw new Overflow();
        return BigInt(product);
    } catch (error) {
        if (!(error instanceof Overflow)) throw error;
        return BigInt(a >>> 1);
    }
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
