function max<T>(source: Iterable<T>): T { let result!: T; let found = false; for (const item of source) { if (!found || item > result) result = item; found = true; } if (!found) throw new Error("Empty sequence"); return result; }

function min<T>(source: Iterable<T>): T { let result!: T; let found = false; for (const item of source) { if (!found || item < result) result = item; found = true; } if (!found) throw new Error("Empty sequence"); return result; }

const N: number = 1000000;

const Reps: number = 300;

function main(): void {
    let data: BigInt64Array = new BigInt64Array(N);
    let state: bigint = 88172645463325252n;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = BigInt.asUintN(64, (BigInt.asUintN(64, (state * 6364136223846793005n)) + 1442695040888963407n)));
        (data[i] = BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asUintN(64, (state >> BigInt(24 & 63))))) % 2000000000000n)) - 1000000000000n)));
    }
    let minSum: bigint = BigInt(0);
    let maxSum: bigint = BigInt(0);
    let spread: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        (state = BigInt.asUintN(64, (BigInt.asUintN(64, (state * 6364136223846793005n)) + 1442695040888963407n)));
        let slot: number = (((Number(BigInt.asUintN(32, (BigInt.asUintN(64, (state >> BigInt(33 & 63)))))) | 0) % N) | 0);
        (data[slot] = BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asUintN(64, (state >> BigInt(20 & 63))))) % 2400000000000n)) - 1200000000000n)));
        let lo: bigint = min(data);
        let hi: bigint = max(data);
        (minSum = BigInt.asIntN(64, (minSum + lo)));
        (maxSum = BigInt.asIntN(64, (maxSum + hi)));
        (spread = BigInt.asIntN(64, (hi - lo)));
    }
    console.log(String(minSum));
    console.log(String(maxSum));
    console.log(String(spread));
    return;
}

main();
