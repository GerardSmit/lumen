function Adjust(first: { value: number }, second: { value: number }): number {
    (first.value = ((first.value + 3) | 0));
    (second.value = (Math.imul(second.value, 2) | 0));
    return ((first.value + second.value) | 0);
}

function Project(input: string): string {
    let a: number = ((input.charCodeAt(2) - 48) | 0);
    let b: number = ((input.charCodeAt(3) - 48) | 0);
    let second: { value: number } = ((input.charCodeAt(0) === 65) ? { get value(): number { return a; }, set value(_reference1Value: number) { a = _reference1Value; } } : { get value(): number { return b; }, set value(_reference2Value: number) { b = _reference2Value; } });
    let result: number = Adjust({ get value(): number { return a; }, set value(_reference3Value: number) { a = _reference3Value; } }, second);
    return ("" + String(result) + ":" + String(a) + ":" + String(b));
}

const Examples: ([string, string])[] = [["A|25", "20:10:5"], ["S|25", "15:5:10"], ["A|00", "12:6:0"], ["S|00", "3:3:0"], ["S|19", "22:4:18"]];

function Run(): number {
    let hash: number = 2166136261;
    for (const [input, expected] of Examples) {
        let result: string = Project(input);
        if ((!(result === expected))) {
            throw new Error(("" + "For \u0027" + input + "\u0027 got \u0027" + result + "\u0027, expected \u0027" + expected + "\u0027."));
        }
        for (const value of new TextEncoder().encode(result)) {
            (hash = (Math.imul((((hash ^ value) >>> 0)), 16777619) >>> 0));
        }
        (hash = (Math.imul((((hash ^ 255) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function main(): void {
    let checksum: bigint = BigInt(0);
    for (let repeat: number = 0; (repeat < 256); (repeat = ((repeat + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + BigInt(Run()))));
    }
    console.log(String(checksum));
    return;
}

main();
