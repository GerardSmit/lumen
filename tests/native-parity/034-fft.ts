const size = 1 << 15;

function fft(re: Float64Array, im: Float64Array, inverse: boolean): void {
    const n = re.length;
    for (let i = 1, j = 0; i < n; i++) {
        let bit = n >>> 1;
        for (; (j & bit) !== 0; bit >>>= 1) j ^= bit;
        j ^= bit;
        if (i < j) {
            const real = re[i];
            const imaginary = im[i];
            re[i] = re[j];
            im[i] = im[j];
            re[j] = real;
            im[j] = imaginary;
        }
    }
    let cosStep = -1;
    let sinStep = 0;
    for (let len = 2; len <= n; len <<= 1) {
        if (len > 2) {
            sinStep = Math.sqrt((1 - cosStep) / 2);
            cosStep = Math.sqrt((1 + cosStep) / 2);
        }
        const ws = inverse ? sinStep : -sinStep;
        const half = len >>> 1;
        for (let start = 0; start < n; start += len) {
            let wr = 1;
            let wi = 0;
            for (let k = 0; k < half; k++) {
                const a = start + k;
                const b = a + half;
                const tr = re[b] * wr - im[b] * wi;
                const ti = re[b] * wi + im[b] * wr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                const next = wr * cosStep - wi * ws;
                wi = wr * ws + wi * cosStep;
                wr = next;
            }
        }
    }
    if (inverse) {
        for (let i = 0; i < n; i++) {
            re[i] /= n;
            im[i] /= n;
        }
    }
}

function main(): void {
    const re = new Float64Array(size);
    const im = new Float64Array(size);
    let seed = 7;
    for (let i = 0; i < size; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        re[i] = (seed >>> 16) / 65536 - 0.5;
    }
    let peakSum = 0;
    for (let round = 0; round < 12; round++) {
        fft(re, im, false);
        let peak = 0;
        let peakIndex = 0;
        for (let i = 1; i < size / 2; i++) {
            const power = re[i] * re[i] + im[i] * im[i];
            if (power > peak) {
                peak = power;
                peakIndex = i;
            }
        }
        peakSum += peakIndex + Math.trunc(peak);
        for (let i = 0; i < size; i++) re[i] *= 1 / (1 + (i * (round + 1) % 64) / 64);
        fft(re, im, true);
    }
    let energy = 0;
    for (let i = 0; i < size; i++) energy += re[i] * re[i] + im[i] * im[i];
    console.log(peakSum);
    console.log(Math.trunc(energy * 1000000));
    console.log(Math.trunc(re[Math.trunc(size / 3)] * 1000000000));
}

main();
