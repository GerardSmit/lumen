const count = 3000000;
const range = 65536;
const rounds = 3;

function countingSort(input: Int32Array, output: Int32Array, counts: Int32Array): void {
    for (let value = 0; value < counts.length; value++) counts[value] = 0;
    for (const x of input) counts[x]++;
    let k = 0;
    for (let value = 0; value < counts.length; value++) {
        for (let c = counts[value]; c > 0; c--) output[k++] = value;
    }
}

function main(): void {
    const input = new Int32Array(count);
    const output = new Int32Array(count);
    const counts = new Int32Array(range);
    let seed = 7;
    let total = 0;
    let allSorted = true;
    for (let round = 0; round < rounds; round++) {
        for (let i = 0; i < input.length; i++) {
            seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
            const x = (seed >>> 8) & 0xFFFF;
            const y = (seed >>> 4) & 0xFFFF;
            input[i] = (x * y) >>> 16;
        }
        countingSort(input, output, counts);
        for (let i = 1; i < output.length; i++) {
            if (output[i - 1] > output[i]) allSorted = false;
        }
        total += output[count / 4] + output[count / 2] * 3 + output[count - 1] * 7;
        console.log(output[count / 2]);
    }
    let distinct = 0;
    for (const c of counts) {
        if (c !== 0) distinct++;
    }
    console.log(allSorted ? "True" : "False");
    console.log(distinct);
    console.log(total);
}

main();
