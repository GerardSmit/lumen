const rows = 4000;

function countNonZeroMod(p: number): number {
    const row = new Int32Array(rows + 1);
    row[0] = 1;
    let nonZero = 0;
    for (let n = 0; n < rows; n++) {
        for (let k = n; k > 0; k--) row[k] = (row[k] + row[k - 1]) % p;
        for (let k = 0; k <= n; k++) {
            if (row[k] !== 0) nonZero++;
        }
    }
    return nonZero;
}

function binomialLucas(n: number, k: number, p: number): number {
    let result = 1;
    while (n > 0 || k > 0) {
        const ni = n % p;
        const ki = k % p;
        if (ki > ni) return 0;
        let numerator = 1;
        let denominator = 1;
        for (let i = 0; i < ki; i++) {
            numerator = numerator * (ni - i) % p;
            denominator = denominator * (i + 1) % p;
        }
        let inverse = 1;
        let base = denominator;
        for (let exponent = p - 2; exponent > 0; exponent >>>= 1) {
            if ((exponent & 1) !== 0) inverse = inverse * base % p;
            base = base * base % p;
        }
        result = result * (numerator * inverse % p) % p;
        n = Math.trunc(n / p);
        k = Math.trunc(k / p);
    }
    return result;
}

function main(): void {
    console.log(countNonZeroMod(2));
    console.log(countNonZeroMod(3));
    console.log(countNonZeroMod(7));
    let lucasSum = 0;
    let lucasZero = 0;
    for (let n = 0; n < 1500; n++) {
        for (let k = 0; k <= n; k += 3) {
            const value = binomialLucas(n, k, 13);
            lucasSum += value;
            if (value === 0) lucasZero++;
        }
    }
    console.log(lucasSum);
    console.log(lucasZero);
}

main();
