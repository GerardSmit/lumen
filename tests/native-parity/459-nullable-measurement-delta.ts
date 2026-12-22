const Repetitions: number = 8192;

function Run(a: number, b: number): bigint {
    let older: number | null = (((((a & 7) >>> 0)) === 0) ? null : ((((a >>> 16) >>> 0)) | 0));
    let newer: number | null = (((((b & 7) >>> 0)) === 0) ? null : ((((b >>> 16) >>> 0)) | 0));
    let delta: number | null = (newer - older);
    return ((delta !== null) ? BigInt.asUintN(64, BigInt((((65536 + (delta)!) | 0)))) : BigInt(0));
}

function Next(state: { value: number }): number {
    (state.value = ((state.value ^ ((state.value << 13) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value >>> 17) >>> 0)) >>> 0));
    (state.value = ((state.value ^ ((state.value << 5) >>> 0)) >>> 0));
    return state.value;
}

function main(): void {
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
