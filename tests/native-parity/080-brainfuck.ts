function main(): void {
    let source: Uint8Array = ((new TextEncoder().encode("\u002B\u002B\u002B\u002B\u002B\u002B\u002B\u002B[\u003E\u002B\u002B\u002B\u002B[\u003E-[\u003E-[\u003E\u002B\u003E\u002B\u002B\u003C\u003C-]\u003C-]\u003E\u003E.\u003E.\u003C\u003C\u003C\u003C-]\u003C-]") + new TextEncoder().encode("\u003E\u003E\u003E\u003E\u003E[-]\u003E[-]\u003C\u003C\u003C\u003C\u003C\u003C")) + new TextEncoder().encode("\u002B\u002B\u002B\u002B\u002B[\u003E\u002B\u002B\u002B\u002B\u002B\u002B\u002B\u002B\u002B\u002B\u003C-]\u003E[\u003E\u002B\u003E\u002B\u003C\u003C-]\u003E[\u003C\u002B\u003E-]\u003E[\u003E\u002B\u002B\u002B\u003C-]\u003E.\u003C\u003C\u003C."));
    let jumps: Int32Array = new Int32Array(source.length);
    let stack: Int32Array = new Int32Array(64);
    let depth: number = 0;
    for (let i: number = 0; (i < source.length); (i = ((i + 1) | 0))) {
        if ((source[i] === 91)) {
            (stack[(depth++)] = i);
        }
        else {
            if ((source[i] === 93)) {
                let open: number = stack[(depth = ((depth - 1) | 0))];
                (jumps[open] = i);
                (jumps[i] = open);
            }
        }
    }
    let tape: Uint8Array = new Uint8Array(30000);
    let checksum: number = 0;
    let outputs: number = 0;
    let executed: bigint = BigInt(0);
    let ptr: number = 0;
    for (let pc: number = 0; (pc < source.length); (pc = ((pc + 1) | 0))) {
        (executed = BigInt.asIntN(64, (executed + 1n)));
        switch (source[pc]) {
            case (62 & 255):
            {
                (ptr = ((ptr + 1) | 0));
                break;
            }
            case (60 & 255):
            {
                (ptr = ((ptr - 1) | 0));
                break;
            }
            case (43 & 255):
            {
                (tape[ptr] = ((tape[ptr] + 1) & 255));
                break;
            }
            case (45 & 255):
            {
                (tape[ptr] = ((tape[ptr] - 1) & 255));
                break;
            }
            case (46 & 255):
            {
                (checksum = (((Math.imul(checksum, 31) >>> 0) + tape[ptr]) >>> 0));
                (outputs = ((outputs + 1) | 0));
                break;
            }
            case (91 & 255):
            {
                if ((tape[ptr] === 0)) {
                    (pc = jumps[pc]);
                }
                break;
            }
            case (93 & 255):
            {
                if ((tape[ptr] !== 0)) {
                    (pc = jumps[pc]);
                }
                break;
            }
        }
    }
    console.log(String(checksum));
    console.log(String(outputs));
    console.log(String(executed));
    console.log(String(ptr));
    return;
}

main();
