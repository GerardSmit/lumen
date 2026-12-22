function Run(data: Int32Array): bigint {
    let left: ([number, number])[] = Array.from({ length: 512 }, () => new ValueTuple());
    let right: ([number, number])[] = Array.from({ length: 512 }, () => new ValueTuple());
    for (let i: number = 0; (i < 512); (i = ((i + 1) | 0))) {
        let leftKey: number = ((data[i] & 31) | 0);
        let rightKey: number = ((data[((512 + i) | 0)] & 31) | 0);
        (left[i] = ([(Math.imul(2, leftKey) | 0), ((1 + (((data[i] >> 5) | 0))) | 0)]).cloneValue());
        (right[i] = ([(((Math.imul(2, rightKey) | 0) + (((1 - (((rightKey & 1) | 0))) | 0))) | 0), ((i + 1) | 0)]).cloneValue());
    }
    left.sort((a, b) => a.CompareTo(b));
    right.sort((a, b) => a.CompareTo(b));
    let first: number = 0;
    let second: number = 0;
    let checksum: bigint = BigInt(0);
    while (((first < left.length) && (second < right.length))) {
        if ((left[first].Key < right[second].Key)) {
            (first = ((first + 1) | 0));
        }
        else {
            if ((left[first].Key > right[second].Key)) {
                (second = ((second + 1) | 0));
            }
            else {
                let key: number = left[first].Key;
                let leftSum: number = 0;
                let rightSum: number = 0;
                while (((first < left.length) && (left[first].Key === key))) {
                    (leftSum = ((leftSum + left[(first++)].Score) | 0));
                }
                while (((second < right.length) && (right[second].Key === key))) {
                    (rightSum = ((rightSum + right[(second++)].Score) | 0));
                }
                (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((key + 1) | 0)))) * BigInt(leftSum))) * BigInt(rightSum))))));
            }
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 273220;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
