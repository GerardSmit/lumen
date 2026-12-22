const Repetitions: number = 8192;

function Run(a: number, b: number): bigint {
    let magnitude: bigint = (((BigInt(a) << BigInt(((((b % 64) >>> 0)) | 0)))) | BigInt(b));
    return BigInt((Math.max(1, Math.ceil(magnitude.toString(2).length / 8)) >>> 0));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
    if ((((Run(0, 0) !== BigInt(1)) || (Run(1, 63) !== BigInt(8))) || (Run(4294967295, 63) !== BigInt(12)))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 2634237721;
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < Repetitions); (i = ((i + 1) | 0))) {
        let a: number = Next({ get value(): number { return state; }, set value(_reference1Value: number) { state = _reference1Value; } });
        let b: number = Next({ get value(): number { return state; }, set value(_reference2Value: number) { state = _reference2Value; } });
        (checksum = BigInt.asUintN(64, (checksum + Run(a, b))));
    }
    console.log(String(checksum));
    return;
}

main();
