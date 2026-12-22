class Op {

}

function Run(code: Int32Array, n: number, steps: { value: bigint }): number {
    let stack: Int32Array = new Int32Array(64);
    let locals: Int32Array = new Int32Array(8);
    let sp: number = 0;
    let pc: number = 0;
    let count: bigint = BigInt(0);
    (locals[2] = n);
    while (true) {
        (count = BigInt.asIntN(64, (count + 1n)));
        let a: number = 0;
        let b: number = 0;
        switch (code[(pc++)]) {
            case 0:
            {
                (stack[(sp++)] = code[(pc++)]);
                break;
            }
            case 1:
            {
                (stack[(sp++)] = locals[code[(pc++)]]);
                break;
            }
            case 2:
            {
                (locals[code[(pc++)]] = stack[(sp = ((sp - 1) | 0))]);
                break;
            }
            case 3:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = ((a + b) | 0));
                break;
            }
            case 4:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = ((a - b) | 0));
                break;
            }
            case 5:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = (Math.imul(a, b) | 0));
                break;
            }
            case 6:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = ((a % b) | 0));
                break;
            }
            case 7:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = ((a ^ b) | 0));
                break;
            }
            case 8:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = ((a >> b) | 0));
                break;
            }
            case 9:
            {
                (b = stack[(sp = ((sp - 1) | 0))]);
                (a = stack[(sp = ((sp - 1) | 0))]);
                (stack[(sp++)] = ((a < b) ? 1 : 0));
                break;
            }
            case 10:
            {
                if ((stack[(sp = ((sp - 1) | 0))] === 0)) {
                    (pc = code[pc]);
                }
                else {
                    (pc = ((pc + 1) | 0));
                }
                break;
            }
            case 11:
            {
                (pc = code[pc]);
                break;
            }
            case 12:
            {
                (steps.value = count);
                return stack[((sp - 1) | 0)];
            }
        }
    }
}

function main(): void {
    let program: Int32Array = new Int32Array([0, 0, 2, 0, 0, 7, 2, 1, 1, 0, 1, 2, 9, 10, 43, 1, 1, 0, 31, 5, 1, 0, 7, 1, 1, 0, 3, 8, 3, 0, 1000003, 6, 2, 1, 1, 0, 0, 1, 3, 2, 0, 11, 8, 1, 1, 12]);
    let total: bigint = BigInt(0);
    for (let round: number = 0; (round < 4); (round = ((round + 1) | 0))) {
        let steps: bigint = 0n;
        let result: number = Run(program, ((250000 + (Math.imul(round, 1000) | 0)) | 0), { get value(): bigint { return steps; }, set value(_reference1Value: bigint) { steps = _reference1Value; } });
        console.log(String(result));
        (total = BigInt.asIntN(64, (total + steps)));
    }
    console.log(String(total));
    return;
}

main();
