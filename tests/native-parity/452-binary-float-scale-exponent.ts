import * as binary from "./support/binary.ts";

const Repetitions: number = 8192;

function Run(a: number, b: number): bigint {
    let number: number = ((((a & 1048575) >>> 0)) + 1);
    return ScaleBits(number, ((((((b % 25) >>> 0)) | 0) - 12) | 0));
}

function ScaleBits(value: number, exponent: number): bigint {
    return binary.doubleToBits(binary.scaleByPowerOfTwo(value, exponent));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function Mix(hash: number, word: number): number {
    let combined: number = ((hash ^ word) >>> 0);
    return (Math.imul(((((((combined << 7) >>> 0)) | (((combined >>> 25) >>> 0))) >>> 0)), 16777619) >>> 0);
}

function main(): void {
    if (((((ScaleBits(1, ((-1074) | 0)) !== BigInt(1)) || (ScaleBits(1, ((-1075) | 0)) !== BigInt(0))) || (ScaleBits(1, 1024) !== 9218868437227405312n)) || (ScaleBits((-0), 20) !== 9223372036854775808n))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 2634237721;
    let checksum: number = 2166136261;
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        let bits: bigint = Run(a, b);
        (checksum = Mix(checksum, (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (bits >> BigInt(32 & 63)))))) >>> 0)));
        (checksum = Mix(checksum, (Number(BigInt.asUintN(32, bits)) >>> 0)));
    }
    console.log(String(checksum));
    return;
}

main();
