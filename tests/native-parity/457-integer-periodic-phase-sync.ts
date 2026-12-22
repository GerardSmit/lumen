const Repetitions: number = 8192;

function Run(a: number, b: number): bigint {
    const FirstPeriod: number = 17;
    const SecondPeriod: number = 29;
    let firstPhase: number = ((a % FirstPeriod) >>> 0);
    let secondPhase: number = ((b % SecondPeriod) >>> 0);
    let aligned: number = firstPhase;
    while ((((aligned % SecondPeriod) >>> 0) !== secondPhase)) {
        (aligned = ((aligned + FirstPeriod) >>> 0));
    }
    return BigInt(aligned);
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
