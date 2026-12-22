export function nextUint32(state: number): number {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return state >>> 0;
}

export function sumPairs(count: number, seed: number, measure: (a: number, b: number) => bigint): bigint {
    let state = seed;
    let checksum = 0n;
    for (let i = 0; i < count; i++) {
        const a = nextUint32(state);
        const b = nextUint32(a);
        state = b;
        checksum = BigInt.asUintN(64, checksum + measure(a, b));
    }
    return checksum;
}

export function randomBytes(length: number, seed: number): Uint8Array {
    const bytes = new Uint8Array(length);
    for (let i = 0; i < bytes.length; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        bytes[i] = seed >>> 24;
    }
    return bytes;
}

export function weightedByteSum(data: Uint8Array): number {
    let result = 0;
    for (let i = 0; i < data.length; i++) result += data[i] * (1 + (i & 31));
    return result;
}

export function cycleChecksum<T>(fixtures: readonly T[], repetitions: number, run: (input: T) => number): number {
    let checksum = 2166136261;
    for (let rep = 0; rep < repetitions; rep++) {
        for (let i = 0; i < fixtures.length; i++) {
            checksum = Math.imul(checksum ^ run(fixtures[(i + rep) % fixtures.length]), 16777619);
        }
    }
    return checksum >>> 0;
}

export function hashCodeUnits(text: string): number {
    let hash = 0;
    for (let i = 0; i < text.length; i++) hash = (Math.imul(hash, 31) + text.charCodeAt(i)) >>> 0;
    return hash;
}
