const degree = 11;
const points = 3000000;

function horner(coeffs: Float64Array, x: number): number {
    let result = coeffs[coeffs.length - 1];
    for (let i = coeffs.length - 2; i >= 0; i--) result = result * x + coeffs[i];
    return result;
}

function hornerDerivative(coeffs: Float64Array, x: number): [number, number] {
    let value = coeffs[coeffs.length - 1];
    let slope = 0;
    for (let i = coeffs.length - 2; i >= 0; i--) {
        slope = slope * x + value;
        value = value * x + coeffs[i];
    }
    return [slope, value];
}

function main(): void {
    const coeffs = new Float64Array(degree + 1);
    for (let i = 0; i <= degree; i++) coeffs[i] = (i % 2 === 0 ? 1 : -1) / (i + 1);
    let sum = 0;
    let slopeSum = 0;
    let signChanges = 0;
    let mismatches = 0;
    let previous = horner(coeffs, -2);
    for (let k = 0; k < points; k++) {
        const x = -2 + 4 * k / points;
        const value = horner(coeffs, x);
        const [slope, check] = hornerDerivative(coeffs, x);
        slopeSum += slope;
        sum += value;
        if (check !== value) mismatches++;
        if ((value < 0) !== (previous < 0)) signChanges++;
        previous = value;
    }
    console.log(Math.trunc(sum * 1000));
    console.log(Math.trunc(slopeSum * 1000));
    console.log(signChanges);
    console.log(mismatches);
}

main();
