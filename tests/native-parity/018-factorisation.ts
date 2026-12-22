function main(): void {
    let largestSum = 0;
    let omegaSum = 0;
    let bigOmegaSum = 0;
    let squareFree = 0;
    let smooth = 0;
    let maxOmega = 0;
    let maxOmegaN = 0;
    for (let n = 2; n <= 250_000; n++) {
        let m = n;
        let largest = 1;
        let omega = 0;
        let bigOmega = 0;
        let repeated = false;
        for (let p = 2; p * p <= m; p++) {
            if (m % p !== 0) continue;
            omega++;
            let exponent = 0;
            while (m % p === 0) {
                m /= p;
                exponent++;
            }
            bigOmega += exponent;
            if (exponent > 1) repeated = true;
            largest = p;
        }
        if (m > 1) {
            omega++;
            bigOmega++;
            largest = m;
        }
        largestSum += largest;
        omegaSum += omega;
        bigOmegaSum += bigOmega;
        if (!repeated) squareFree++;
        if (largest <= 7) smooth++;
        if (omega > maxOmega) {
            maxOmega = omega;
            maxOmegaN = n;
        }
    }
    const semiprime = 1_000_036_000_099;
    let factor = 0;
    for (let p = 3; p * p <= semiprime; p += 2) {
        if (semiprime % p === 0) {
            factor = p;
            break;
        }
    }
    console.log(largestSum);
    console.log(omegaSum);
    console.log(bigOmegaSum);
    console.log(squareFree);
    console.log(smooth);
    console.log(maxOmega);
    console.log(maxOmegaN);
    console.log(factor);
}

main();
