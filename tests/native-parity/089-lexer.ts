class TokenKind {

}

class LexState {

}

const SourceSize: number = ((1 << 23) | 0);

function Generate(buffer: Uint8Array): void {
    let operators: Uint8Array = new Uint8Array([(43 & 255), (45 & 255), (42 & 255), (61 & 255), (60 & 255), (62 & 255), (40 & 255), (41 & 255), (123 & 255), (125 & 255), (59 & 255), (44 & 255)]);
    let identifierTail: Uint8Array = new Uint8Array([(97 & 255), (98 & 255), (99 & 255), (120 & 255), (121 & 255), (122 & 255), (95 & 255), (48 & 255), (49 & 255), (57 & 255)]);
    let comment: Uint8Array = new Uint8Array([(47 & 255), (47 & 255), (32 & 255), (110 & 255), (111 & 255), (116 & 255), (101 & 255), (10 & 255)]);
    let seed: number = 77;
    let i: number = 0;
    let size: number = buffer.length;
    while ((i < size)) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        let r: number = ((seed >>> 8) >>> 0);
        let kind: number = ((((r % 16) >>> 0)) | 0);
        let length: number = ((1 + (((((((r >>> 4) >>> 0)) % 9) >>> 0)) | 0)) | 0);
        if ((kind < 6)) {
            for (let k: number = 0; ((k < length) && (i < size)); (k = ((k + 1) | 0))) {
                (buffer[(i++)] = ((k === 0) ? ((((97 + (((((r >>> (((k + 8) | 0))) >>> 0)) % 26) >>> 0)) >>> 0)) & 255) : identifierTail[(((((((r >>> (((k + 8) | 0))) >>> 0)) % 10) >>> 0)) | 0)]));
            }
        }
        else {
            if ((kind < 9)) {
                for (let k: number = 0; ((k < length) && (i < size)); (k = ((k + 1) | 0))) {
                    (buffer[(i++)] = ((((48 + (((((r >>> (((k + 8) | 0))) >>> 0)) % 10) >>> 0)) >>> 0)) & 255));
                }
            }
            else {
                if ((kind < 13)) {
                    (buffer[(i++)] = operators[(((((((r >>> 8) >>> 0)) % 12) >>> 0)) | 0)]);
                }
                else {
                    if ((kind < 14)) {
                        for (let k: number = 0; ((k < comment.length) && (i < size)); (k = ((k + 1) | 0))) {
                            (buffer[(i++)] = comment[k]);
                        }
                    }
                    else {
                        if ((kind < 15)) {
                            (buffer[(i++)] = (((((((((r >>> 8) >>> 0)) % 2) >>> 0) !== 0) ? 47 : 35)) & 255));
                        }
                        else {
                            (buffer[(i++)] = (((((((((r >>> 8) >>> 0)) % 3) >>> 0) === 0) ? 10 : 32)) & 255));
                        }
                    }
                }
            }
        }
        if (((i < size) && ((((((r >>> 20) >>> 0)) % 2) >>> 0) === 0))) {
            (buffer[(i++)] = (32 & 255));
        }
    }
}

function IsAlpha(c: number): boolean {
    return (((((c >= 97) && (c <= 122))) || (((c >= 65) && (c <= 90)))) || (c === 95));
}

function IsDigit(c: number): boolean {
    return ((c >= 48) && (c <= 57));
}

function IsOperator(c: number): boolean {
    return ((value1: number) => ((((((((((((value1 === 43) || (value1 === 45)) || (value1 === 42)) || (value1 === 61)) || (value1 === 60)) || (value1 === 62)) || (value1 === 40)) || (value1 === 41)) || (value1 === 123)) || (value1 === 125)) || (value1 === 59)) || (value1 === 44)))(c);
}

function main(): void {
    let source: Uint8Array = new Uint8Array(SourceSize);
    Generate(source);
    let counts: BigInt64Array = new BigInt64Array(5);
    let numberSum: bigint = BigInt(0);
    let identifierHash: number = 0;
    let lines: number = 1;
    let longest: number = 0;
    let state: number = 0;
    let start: number = 0;
    let value: number = 0;
    let hash: number = 0;
    for (let i: number = 0; (i <= source.length); (i = ((i + 1) | 0))) {
        let c: number = ((i < source.length) ? source[i] : 0);
        switch (state) {
            case 1:
            {
                if ((IsAlpha(c) || IsDigit(c))) {
                    (hash = (((Math.imul(hash, 31) >>> 0) + (c >>> 0)) >>> 0));
                    continue;
                }
                (counts[0] = BigInt.asIntN(64, (counts[0] + 1n)));
                (identifierHash = ((identifierHash ^ hash) >>> 0));
                (longest = (Math.max(longest, ((i - start) | 0)) | 0));
                (state = 0);
                break;
            }
            case 2:
            {
                if (IsDigit(c)) {
                    (value = ((((((Math.imul(value, 10) | 0) + (((c - 48) | 0))) | 0)) % 1000000007) | 0));
                    continue;
                }
                (counts[1] = BigInt.asIntN(64, (counts[1] + 1n)));
                (numberSum = BigInt.asIntN(64, (numberSum + BigInt(value))));
                (state = 0);
                break;
            }
            case 3:
            {
                if ((c === 47)) {
                    (state = 4);
                    continue;
                }
                (counts[2] = BigInt.asIntN(64, (counts[2] + 1n)));
                (state = 0);
                break;
            }
            case 4:
            {
                if (((c !== 10) && (c !== 0))) {
                    continue;
                }
                (counts[3] = BigInt.asIntN(64, (counts[3] + 1n)));
                (state = 0);
                break;
            }
        }
        if ((c === 0)) {
            break;
        }
        if ((c === 10)) {
            (lines = ((lines + 1) | 0));
        }
        else {
            if ((c === 32)) {
                continue;
            }
            else {
                if (IsAlpha(c)) {
                    (state = 1);
                    (start = i);
                    (hash = (c >>> 0));
                }
                else {
                    if (IsDigit(c)) {
                        (state = 2);
                        (value = ((c - 48) | 0));
                    }
                    else {
                        if ((c === 47)) {
                            (state = 3);
                        }
                        else {
                            if (IsOperator(c)) {
                                (counts[2] = BigInt.asIntN(64, (counts[2] + 1n)));
                            }
                            else {
                                (counts[4] = BigInt.asIntN(64, (counts[4] + 1n)));
                            }
                        }
                    }
                }
            }
        }
    }
    for (const count of counts) {
        console.log(String(count));
    }
    console.log(String(numberSum));
    console.log(String(identifierHash));
    console.log(String(lines));
    console.log(String(longest));
    return;
}

main();
