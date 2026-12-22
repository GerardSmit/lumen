class Node {
    Weight: bigint = 0n;

    Parent: number = 0;

    Alive: boolean = false;

    cloneValue(): Node { return Object.assign(Object.create(Node.prototype) as Node, { Weight: this.Weight, Parent: this.Parent, Alive: this.Alive }); }
}

const InputSize: number = ((1 << 22) | 0);

const BlockSize: number = 16384;

const Symbols: number = 256;

function Generate(buffer: Uint8Array): void {
    let seed: number = 2654435769;
    for (let i: number = 0; (i < buffer.length); (i = ((i + 1) | 0))) {
        (seed = ((seed ^ ((seed << 13) >>> 0)) >>> 0));
        (seed = ((seed ^ ((seed >>> 17) >>> 0)) >>> 0));
        (seed = ((seed ^ ((seed << 5) >>> 0)) >>> 0));
        let a: number = ((seed & 255) >>> 0);
        let b: number = (((((seed >>> 8) >>> 0)) & 255) >>> 0);
        let skew: number = ((((((i >> 14) | 0)) >>> 0) & 7) >>> 0);
        (buffer[i] = ((((((((Math.imul(a, b) >>> 0)) >>> ((((8 + (((skew & 3) >>> 0))) >>> 0)) | 0)) >>> 0) ^ skew) >>> 0)) & 255));
    }
}

function CodeLengths(freq: Int32Array, lengths: Int32Array, nodes: (Node)[]): number {
    let alive: number = 0;
    for (let s: number = 0; (s < Symbols); (s = ((s + 1) | 0))) {
        (lengths[s] = 0);
        (nodes[s] = Object.assign(new Node(), { Weight: BigInt(freq[s]), Parent: ((-1) | 0), Alive: (freq[s] > 0) }));
        if ((freq[s] > 0)) {
            (alive = ((alive + 1) | 0));
        }
    }
    if ((alive === 1)) {
        for (let s: number = 0; (s < Symbols); (s = ((s + 1) | 0))) {
            if ((freq[s] > 0)) {
                (lengths[s] = 1);
            }
        }
        return 1;
    }
    let count: number = Symbols;
    while ((alive > 1)) {
        let a: number = ((-1) | 0);
        let b: number = ((-1) | 0);
        for (let n: number = 0; (n < count); (n = ((n + 1) | 0))) {
            if ((!nodes[n].Alive)) {
                continue;
            }
            if (((a < 0) || (nodes[n].Weight < nodes[a].Weight))) {
                (b = a);
                (a = n);
            }
            else {
                if (((b < 0) || (nodes[n].Weight < nodes[b].Weight))) {
                    (b = n);
                }
            }
        }
        (nodes[count] = Object.assign(new Node(), { Weight: BigInt.asIntN(64, (nodes[a].Weight + nodes[b].Weight)), Parent: ((-1) | 0), Alive: true }));
        (nodes[a].Alive = false);
        (nodes[b].Alive = false);
        (nodes[a].Parent = count);
        (nodes[b].Parent = count);
        (count = ((count + 1) | 0));
        (alive = ((alive - 1) | 0));
    }
    let maxLength: number = 0;
    for (let s: number = 0; (s < Symbols); (s = ((s + 1) | 0))) {
        if ((freq[s] === 0)) {
            continue;
        }
        let length: number = 0;
        for (let n: number = s; (nodes[n].Parent >= 0); (n = nodes[n].Parent)) {
            (length = ((length + 1) | 0));
        }
        (lengths[s] = length);
        (maxLength = (Math.max(maxLength, length) | 0));
    }
    return maxLength;
}

function main(): void {
    let input: Uint8Array = new Uint8Array(InputSize);
    Generate(input);
    let freq: Int32Array = new Int32Array(Symbols);
    let lengths: Int32Array = new Int32Array(Symbols);
    let nodes: (Node)[] = Array.from({ length: (Math.imul(2, Symbols) | 0) }, () => new Node());
    let totalBits: bigint = BigInt(0);
    let longest: number = 0;
    let signature: number = 0;
    for (let block: number = 0; (block < InputSize); (block = ((block + BlockSize) | 0))) {
        for (let s: number = 0; (s < Symbols); (s = ((s + 1) | 0))) {
            (freq[s] = 0);
        }
        for (let i: number = block; (i < ((block + BlockSize) | 0)); (i = ((i + 1) | 0))) {
            (freq[input[i]] = ((freq[input[i]] + 1) | 0));
        }
        (longest = (Math.max(longest, CodeLengths(freq, lengths, nodes)) | 0));
        for (let s: number = 0; (s < Symbols); (s = ((s + 1) | 0))) {
            (totalBits = BigInt.asIntN(64, (totalBits + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(freq[s])) * BigInt(lengths[s]))))));
            (signature = (((Math.imul(signature, 33) >>> 0) + (lengths[s] >>> 0)) >>> 0));
        }
    }
    console.log(String(totalBits));
    console.log(String(BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(InputSize)) * BigInt(8)))));
    console.log(String(longest));
    console.log(String(signature));
    return;
}

main();
