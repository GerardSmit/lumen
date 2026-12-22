import { sumPairs } from "./support/inputs.ts";

type Box = { kind: "u16" | "u32"; value: number };

function run(a: number, b: number): bigint {
    const sample: Box = (a & 7) === 0 ? { kind: "u16", value: b & 65535 } : { kind: "u32", value: b };
    return (BigInt(sample.value) << 1n) | (sample.kind === "u16" ? 1n : 0n);
}

if (run(0, 65536) !== 1n || run(1, 65536) !== 131072n || run(1, 0xFFFFFFFF) !== 8589934590n) {
    throw new Error("Incorrect projection or width tag");
}
console.log(sumPairs(8192, 0x9d034719, run).toString());
