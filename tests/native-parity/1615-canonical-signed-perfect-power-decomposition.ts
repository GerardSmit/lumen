const Width: number = 1;

const Repetitions: number = 64;

const Inputs: Int32Array = new Int32Array([0, 1, ((-1) | 0), 2, ((-2) | 0), 64, ((-64) | 0), 729, ((-729) | 0), 16, ((-16) | 0), 81, ((-81) | 0), ((-500) | 0), 21, 909, ((-724) | 0), 366, 809, 786, ((-457) | 0), 838, ((-272) | 0), 672, 1018, ((-233) | 0), 490, ((-663) | 0), ((-293) | 0), ((-545) | 0), 124, 976, ((-579) | 0), ((-585) | 0), ((-467) | 0), 377, 529, ((-637) | 0), 219, 886, ((-82) | 0), 209, 643, 916, ((-1037) | 0), ((-457) | 0), 340, 174, 1037, ((-311) | 0), ((-27) | 0), ((-264) | 0), 309, 670, ((-552) | 0), ((-463) | 0), ((-468) | 0), ((-971) | 0), 659, ((-1010) | 0), ((-363) | 0), ((-245) | 0), ((-748) | 0), 505, 307, 692, 309, ((-864) | 0), ((-346) | 0), 35, ((-1025) | 0), ((-646) | 0)]);

const Expected: Int32Array = new Int32Array([1, 17, ((-15) | 0), 33, ((-31) | 0), 38, ((-61) | 0), 54, ((-141) | 0), 36, ((-255) | 0), 52, ((-1295) | 0), ((-7999) | 0), 337, 14545, ((-11583) | 0), 5857, 12945, 12577, ((-7311) | 0), 13409, ((-4351) | 0), 10753, 16289, ((-3727) | 0), 7841, ((-10607) | 0), ((-4687) | 0), ((-8719) | 0), 1985, 15617, ((-9263) | 0), ((-9359) | 0), ((-7471) | 0), 6033, 370, ((-10191) | 0), 3505, 14177, ((-1311) | 0), 3345, 10289, 14657, ((-16591) | 0), ((-7311) | 0), 5441, 2785, 16593, ((-4975) | 0), ((-45) | 0), ((-4223) | 0), 4945, 10721, ((-8831) | 0), ((-7407) | 0), ((-7487) | 0), ((-15535) | 0), 10545, ((-16159) | 0), ((-5807) | 0), ((-3919) | 0), ((-11967) | 0), 8081, 4913, 11073, 4945, ((-13823) | 0), ((-5535) | 0), 561, ((-16399) | 0), ((-10335) | 0)]);

function Solve(x: Int32Array): number {
    let raw: number = x[0];
    let n: number = (Math.abs(raw) | 0);
    let total: number = 0;
    if ((n < 2)) {
        return (((Math.imul(16, raw) | 0) + 1) | 0);
    }
    for (let i: number = 2; (i <= n); (i = ((i + 1) | 0))) {
        if ((((n % i) | 0) !== 0)) {
            continue;
        }
        let exponent: number = 0;
        do {
            (exponent = ((exponent + 1) | 0));
            (n = ((n / i) | 0));
        }
        while ((((n % i) | 0) === 0));
        let k: number = exponent;
        while ((k !== 0)) {
            let r: number = ((total % k) | 0);
            (total = k);
            (k = r);
        }
    }
    if ((raw < 0)) {
        while (((((total & 1) | 0)) === 0)) {
            (total = ((total / 2) | 0));
        }
    }
    for (let b: number = 2; (b <= (Math.abs(raw) | 0)); (b = ((b + 1) | 0))) {
        let power: number = 1;
        for (let i: number = 0; ((i < total) && (power <= (Math.abs(raw) | 0))); (i = ((i + 1) | 0))) {
            (power = (Math.imul(power, b) | 0));
        }
        if ((power === (Math.abs(raw) | 0))) {
            return (((Math.imul((((raw < 0) ? ((-16) | 0) : 16)), b) | 0) + total) | 0);
        }
    }
    return 0;
}

function main(): void {
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < Expected.length); (i = ((i + 1) | 0))) {
            let result: number = Solve(Inputs.subarray((Math.imul(i, Width) | 0), ((Math.imul(i, Width) | 0) + Width)));
            if ((result !== Expected[i])) {
                console.error(("" + "Fixture " + String(i) + " expected " + String(Expected[i]) + " but got " + String(result) + "."));
                throw new Error("Main returned " + 1);
            }
            (checksum = (Math.imul((((checksum ^ (result >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
