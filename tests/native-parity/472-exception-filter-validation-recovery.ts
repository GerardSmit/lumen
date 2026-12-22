import { sumPairs } from "./support/inputs.ts";

class PacketError extends Error {
    readonly code: number;

    constructor(code: number) {
        super("Invalid packet");
        this.code = code;
    }
}

function run(a: number, b: number): bigint {
    try {
        const code = a & 255;
        if (code < 24) throw new PacketError(code);
        return BigInt(code * (b & 255));
    } catch (error) {
        if (!(error instanceof PacketError)) throw error;
        if ((error.code & 1) === 0) return BigInt(error.code);
        return BigInt((b & 31) + 1);
    }
}

if (run(24, 7) !== 168n || run(4, 0) !== 4n || run(3, 0) !== 1n) throw new Error("Invalid recovery result");
console.log(sumPairs(8192, 0x9d034719, run).toString());
