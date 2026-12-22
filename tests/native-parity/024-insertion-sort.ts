const blockSize = 48;
const blocks = 40000;

function insertionSort(a: Int32Array): void {
    for (let i = 1; i < a.length; i++) {
        const value = a[i];
        let j = i - 1;
        while (j >= 0 && a[j] > value) {
            a[j + 1] = a[j];
            j--;
        }
        a[j + 1] = value;
    }
}

function isSorted(a: Int32Array): boolean {
    for (let i = 1; i < a.length; i++) {
        if (a[i - 1] > a[i]) return false;
    }
    return true;
}

function main(): void {
    const a = new Int32Array(blockSize * blocks);
    let seed = 42;
    for (let i = 0; i < a.length; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        a[i] = (seed >>> 16) - 32768;
    }
    let medians = 0;
    let unsortedBlocks = 0;
    for (let b = 0; b < blocks; b++) {
        const block = a.subarray(b * blockSize, (b + 1) * blockSize);
        insertionSort(block);
        if (!isSorted(block)) unsortedBlocks++;
        medians += block[blockSize / 2];
    }
    let lowest = a[0];
    let highest = a[blockSize - 1];
    for (let b = 1; b < blocks; b++) {
        lowest = Math.min(lowest, a[b * blockSize]);
        highest = Math.max(highest, a[b * blockSize + blockSize - 1]);
    }
    console.log(unsortedBlocks);
    console.log(medians);
    console.log(lowest);
    console.log(highest);
}

main();
