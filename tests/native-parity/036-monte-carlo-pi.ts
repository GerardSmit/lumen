let state = 0x9E3779B97F4A7C15n;
function nextDouble(): number {
    state = BigInt.asUintN(64, state ^ (state << 13n));
    state ^= state >> 7n;
    state = BigInt.asUintN(64, state ^ (state << 17n));
    return Number(state >> 11n) * (1 / 9007199254740992);
}

function main(): void {
    const samples = 8000000;
    let insideCircle = 0;
    let insideSphere = 0;
    let weighted = 0;
    for (let i = 0; i < samples; i++) {
        const x = nextDouble();
        const y = nextDouble();
        const r2 = x * x + y * y;
        if (r2 <= 1) {
            insideCircle++;
            weighted += 1 - r2;
            const z = nextDouble();
            if (r2 + z * z <= 1) insideSphere++;
        }
    }
    const pi = 4 * insideCircle / samples;
    const sphere = 8 * insideSphere / samples;
    console.log(insideCircle);
    console.log(insideSphere);
    console.log(Math.trunc(pi * 1000000));
    console.log(Math.trunc(sphere * 1000000));
    console.log(Math.trunc(weighted / samples * 1000000000));
}

main();
