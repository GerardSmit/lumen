const count = 400000;

function shellSort(a: Int32Array): void {
    const gaps = [186796, 83020, 36898, 16399, 7288, 3239, 1750, 701, 301, 132, 57, 23, 10, 4, 1];
    for (const gap of gaps) {
        for (let i = gap; i < a.length; i++) {
            const value = a[i];
            let j = i;
            while (j >= gap && a[j - gap] > value) {
                a[j] = a[j - gap];
                j -= gap;
            }
            a[j] = value;
        }
    }
}

function main(): void {
    const a = new Int32Array(count);
    let seed = 123456789;
    for (let i = 0; i < a.length; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        a[i] = (seed & 0x7FFFFFFF) - 1000000000;
    }
    shellSort(a);
    let sorted = true;
    for (let i = 1; i < a.length; i++) {
        if (a[i - 1] > a[i]) sorted = false;
    }
    let sum = 0;
    for (let i = 0; i < a.length; i += 1000) sum += a[i];
    console.log(sorted ? "True" : "False");
    console.log(a[0]);
    console.log(a[count / 2]);
    console.log(a[count - 1]);
    console.log(sum);
}

main();
