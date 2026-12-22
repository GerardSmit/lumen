const n = 700;

function entry(i: number, j: number): number {
    return 1 / ((i + j) * (i + j + 1) / 2 + i + 1);
}

function multiply(v: Float64Array, result: Float64Array, tmp: Float64Array): void {
    for (let i = 0; i < tmp.length; i++) {
        let sum = 0;
        for (let j = 0; j < v.length; j++) sum += entry(i, j) * v[j];
        tmp[i] = sum;
    }
    for (let i = 0; i < result.length; i++) {
        let sum = 0;
        for (let j = 0; j < tmp.length; j++) sum += entry(j, i) * tmp[j];
        result[i] = sum;
    }
}

function main(): void {
    const u = new Float64Array(n);
    const v = new Float64Array(n);
    const tmp = new Float64Array(n);
    for (let i = 0; i < n; i++) u[i] = 1;
    for (let i = 0; i < 10; i++) {
        multiply(u, v, tmp);
        multiply(v, u, tmp);
    }
    let vBv = 0;
    let vv = 0;
    for (let i = 0; i < n; i++) {
        vBv += u[i] * v[i];
        vv += v[i] * v[i];
    }
    console.log(Math.trunc(Math.sqrt(vBv / vv) * 1000000000));
    console.log(Math.trunc(vv * 1000000));
}

main();
