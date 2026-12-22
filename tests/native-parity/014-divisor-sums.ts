const limit = 2_000_000;

function main(): void {
    const sigma = new Uint32Array(limit + 1);
    for (let d = 1; d <= limit / 2; d++) {
        for (let m = 2 * d; m <= limit; m += d) sigma[m] += d;
    }
    let perfect = 0;
    let perfectSum = 0;
    let abundant = 0;
    let deficient = 0;
    for (let n = 2; n <= limit; n++) {
        if (sigma[n] === n) {
            perfect++;
            perfectSum += n;
        } else if (sigma[n] > n) abundant++;
        else deficient++;
    }
    let amicable = 0;
    let amicableSum = 0;
    for (let a = 2; a <= limit; a++) {
        const b = sigma[a];
        if (b > a && b <= limit && sigma[b] === a) {
            amicable++;
            amicableSum += a + b;
        }
    }
    let brutePerfect = 0;
    for (let n = 2; n <= 10_000; n++) {
        let sum = 1;
        for (let d = 2; d * d <= n; d++) {
            if (n % d === 0) {
                sum += d;
                if (d * d !== n) sum += n / d;
            }
        }
        if (sum === n) brutePerfect += n;
    }
    console.log(perfect);
    console.log(perfectSum);
    console.log(abundant);
    console.log(deficient);
    console.log(amicable);
    console.log(amicableSum);
    console.log(brutePerfect);
}

main();
