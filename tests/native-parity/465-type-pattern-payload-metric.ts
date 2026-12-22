import { sumPairs } from "./support/inputs.ts";

class RangeValue {
    readonly low: number;
    readonly high: number;

    constructor(low: number, high: number) {
        this.low = low;
        this.high = high;
    }
}

class FlagValue {
    readonly active: boolean;
    constructor(active: boolean) { this.active = active; }
}

function run(a: number, b: number): bigint {
    let payload: number | RangeValue | FlagValue | Uint8Array;
    switch (a & 3) {
        case 0: payload = b & 65535; break;
        case 1: payload = new RangeValue(a & 255, b & 255); break;
        case 2: payload = new FlagValue((b & 1) !== 0); break;
        default: payload = new Uint8Array(b & 15);
    }
    if (typeof payload === "number") return BigInt(Math.trunc(payload / 3));
    if (payload instanceof RangeValue) return BigInt(Math.abs(payload.high - payload.low));
    if (payload instanceof FlagValue) return payload.active ? 5n : 1n;
    return BigInt(payload.length * 7);
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
