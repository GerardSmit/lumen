import { sumPairs } from "./support/inputs.ts";

function run(a: number, b: number): bigint {
    const baseline = (a & 65535) + 1;
    const changed = b & 65535;
    return 1000n * BigInt(Math.abs(changed - baseline)) / BigInt(baseline);
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
