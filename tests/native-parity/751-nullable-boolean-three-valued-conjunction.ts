function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

function Read(value: number): boolean | null {
    return ((value1: number) => { if ((value1 === 84)) return true; if ((value1 === 70)) return false; if (true) return null; throw new Error("Switch expression has no matching arm"); })(value);
}

function Write(value: boolean | null): number {
    return (((value2: boolean | null) => (value2 === true))(value) ? 84 : (((value3: boolean | null) => (value3 === false))(value) ? 70 : 63));
}

function Project(input: string): string {
    let left: boolean | null = Read(input.charCodeAt(0));
    let right: boolean | null = Read(input.charCodeAt(1));
    return fromCodeUnits(new Uint16Array([Write((left & right)), Write((left | right)), Write((left ^ right)), Write((!left))]));
}

const Examples: ([string, string])[] = [["TT", "TTFF"], ["TF", "FTTF"], ["T?", "?T?F"], ["FT", "FTTT"], ["FF", "FFFT"], ["F?", "F??T"], ["?T", "?T??"], ["?F", "F???"], ["??", "????"]];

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
