class Token {
    Kind: number = 0;

    Value: number = 0;

    constructor(kind: number = 0, value: number = 0) {
        (this.Kind = kind);
        (this.Value = value);
    }

    cloneValue(): Token { return Object.assign(Object.create(Token.prototype) as Token, { Kind: this.Kind, Value: this.Value }); }
}

class ArrayStack<T> {
    items: (T)[] = null!;

    count: number = 0;

    constructor(capacity: number) {
        (this.items = new Array<T>(capacity).fill((undefined as T)));
    }

    get Count(): number { return this.count; }

    Clear(): void {
        (this.count = 0);
    }

    Push(item: T): void {
        (this.items[(this.count++)] = item);
    }

    Pop(): T {
        return this.items[(this.count = ((this.count - 1) | 0))];
    }

    Peek(): T {
        return this.items[((this.count - 1) | 0)];
    }
}

class ExpressionEngine {
    seed: number = 4321;

    operators: ArrayStack<Token> = null!;

    values: ArrayStack<bigint> = null!;

    constructor(capacity: number) {
        (this.operators = new ArrayStack<Token>(capacity));
        (this.values = new ArrayStack<bigint>(capacity));
    }

    NextRandom(): number {
        (this.seed = (((Math.imul(this.seed, 1103515245) >>> 0) + 12345) >>> 0));
        return ((this.seed >>> 16) >>> 0);
    }

    Generate(output: (Token)[], n: number, depth: number): number {
        if (((depth === 0) || (((this.NextRandom() % 4) >>> 0) === 0))) {
            (output[n] = new Token(0, ((((this.NextRandom() % 1000) >>> 0)) | 0)));
            return ((n + 1) | 0);
        }
        let open: boolean = (((this.NextRandom() % 3) >>> 0) === 0);
        if (open) {
            (output[(n++)] = new Token(4));
        }
        (n = this.Generate(output, n, ((depth - 1) | 0)));
        let op: number = ((this.NextRandom() % 3) >>> 0);
        (output[(n++)] = new Token(((op === 0) ? 1 : ((op === 1) ? 2 : 3))));
        (n = this.Generate(output, n, ((depth - 1) | 0)));
        if (open) {
            (output[(n++)] = new Token(5));
        }
        return n;
    }

    static Precedence(kind: number): number {
        return ((value1: number) => { if ((value1 === 3)) return 2; if ((value1 === 4)) return 0; if (true) return 1; throw new Error("Switch expression has no matching arm"); })(kind);
    }

    ToPostfix(input: (Token)[], n: number, output: (Token)[]): number {
        let count: number = 0;
        this.operators.Clear();
        for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
            let t: Token = (input[i]).cloneValue();
            switch (t.Kind) {
                case 0:
                {
                    (output[(count++)] = (t).cloneValue());
                    break;
                }
                case 4:
                {
                    this.operators.Push((t).cloneValue());
                    break;
                }
                case 5:
                {
                    while ((this.operators.Peek().Kind !== 4)) {
                        (output[(count++)] = (this.operators.Pop()).cloneValue());
                    }
                    this.operators.Pop();
                    break;
                }
                default:
                {
                    while (((this.operators.Count > 0) && (ExpressionEngine.Precedence(this.operators.Peek().Kind) >= ExpressionEngine.Precedence(t.Kind)))) {
                        (output[(count++)] = (this.operators.Pop()).cloneValue());
                    }
                    this.operators.Push((t).cloneValue());
                    break;
                }
            }
        }
        while ((this.operators.Count > 0)) {
            (output[(count++)] = (this.operators.Pop()).cloneValue());
        }
        return count;
    }

    Evaluate(postfix: (Token)[], n: number): number {
        this.values.Clear();
        for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
            let t: Token = (postfix[i]).cloneValue();
            if ((t.Kind === 0)) {
                this.values.Push(BigInt(t.Value));
                continue;
            }
            let b: bigint = this.values.Pop();
            let a: bigint = this.values.Pop();
            let r: bigint = ((value2: number) => { if ((value2 === 1)) return BigInt.asIntN(64, ((BigInt.asIntN(64, (a + b))) % 1000003n)); if ((value2 === 2)) return BigInt.asIntN(64, ((BigInt.asIntN(64, (BigInt.asIntN(64, (a - b)) + 1000003n))) % 1000003n)); if (true) return BigInt.asIntN(64, (BigInt.asIntN(64, (a * b)) % 1000003n)); throw new Error("Switch expression has no matching arm"); })(t.Kind);
            this.values.Push(r);
        }
        return (Number(BigInt.asUintN(32, this.values.Pop())) | 0);
    }
}

const Expressions: number = 40000;

const MaxTokens: number = 4096;

function main(): void {
    let engine: ExpressionEngine = new ExpressionEngine(MaxTokens);
    let infix: (Token)[] = Array.from({ length: MaxTokens }, () => new Token());
    let postfix: (Token)[] = Array.from({ length: MaxTokens }, () => new Token());
    let total: bigint = BigInt(0);
    let tokens: bigint = BigInt(0);
    let maxTokens: number = 0;
    let zeros: number = 0;
    for (let e: number = 0; (e < Expressions); (e = ((e + 1) | 0))) {
        let n: number = engine.Generate(infix, 0, 9);
        let m: number = engine.ToPostfix(infix, n, postfix);
        let value: number = engine.Evaluate(postfix, m);
        (total = BigInt.asIntN(64, (total + BigInt(value))));
        (tokens = BigInt.asIntN(64, (tokens + BigInt(n))));
        if ((n > maxTokens)) {
            (maxTokens = n);
        }
        if ((value === 0)) {
            (zeros = ((zeros + 1) | 0));
        }
    }
    console.log(String(total));
    console.log(String(tokens));
    console.log(String(maxTokens));
    console.log(String(zeros));
    return;
}

main();
