import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let undo: (number)[] = [];
    let redo: (number)[] = [];
    let current: number = 0;
    let checksum: bigint = BigInt(0);
    for (const command of data) {
        switch (((command & 7) | 0)) {
            case 0:
            {
                let previous: number = 0;
                if (_dotnetCollections.tryTake(undo, { get value(): number { return previous; }, set value(_reference1Value: number) { previous = _reference1Value; } }, 0, false, true)) {
                    redo.push(current);
                    (current = previous);
                }
                break;
            }
            case 1:
            {
                let restored: number = 0;
                if (_dotnetCollections.tryTake(redo, { get value(): number { return restored; }, set value(_reference2Value: number) { restored = _reference2Value; } }, 0, false, true)) {
                    undo.push(current);
                    (current = restored);
                }
                break;
            }
            default:
            {
                undo.push(current);
                (redo.length = 0);
                (current = (((((((current + command) | 0) - 98) | 0)) & 4095) | 0));
                break;
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(((current + (Math.imul(13, undo.length) | 0)) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 286162;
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
