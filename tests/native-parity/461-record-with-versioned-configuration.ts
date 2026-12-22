import { sumPairs } from "./support/inputs.ts";

type Configuration = Readonly<{ timeout: number; capacity: number; version: number }>;

function observe(hash: number, value: Configuration): number {
    hash = Math.imul(hash ^ value.timeout, 16777619);
    hash = Math.imul(hash ^ value.capacity, 16777619);
    return Math.imul(hash ^ value.version, 16777619) >>> 0;
}

function run(a: number, b: number): bigint {
    const initial: Configuration = { timeout: a & 65535, capacity: b & 65535, version: a >>> 16 };
    const updated: Configuration = { ...initial, version: initial.version + 1, timeout: initial.timeout + 100 };
    const resized: Configuration = { ...updated, capacity: updated.capacity + 9 };
    const hash = observe(observe(2166136261, initial), updated);
    return BigInt(observe(hash, resized));
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
