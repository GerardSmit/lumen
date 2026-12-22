import * as _dotnetParsing from "./support/parsing.ts";

function Project(input: string): string {
    if ((!input.startsWith("_Z"))) {
        return "invalid";
    }
    let pos: number = 2;
    let nested: boolean = ((pos < input.length) && (input.charCodeAt(pos) === 78));
    if (nested) {
        (pos = ((pos + 1) | 0));
    }
    let components: (string)[] = [];
    do {
        let from: number = pos;
        while (((pos < input.length) && (input.charCodeAt(pos) >= 48 && input.charCodeAt(pos) <= 57))) {
            (pos = ((pos + 1) | 0));
        }
        let length: number = 0;
        if (((((pos === from) || (!_dotnetParsing.tryParseInt(input.slice(from, from + ((pos - from) | 0)), { get value(): number { return length; }, set value(_reference1Value: number) { length = _reference1Value; } }, true))) || (length <= 0)) || (length > ((input.length - pos) | 0)))) {
            return "invalid";
        }
        components.push(input.slice(pos, pos + length));
        (pos = ((pos + length) | 0));
    }
    while (((nested && (pos < input.length)) && (input.charCodeAt(pos) !== 69)));
    if ((nested && (((pos === input.length) || (input.charCodeAt((pos++)) !== 69))))) {
        return "invalid";
    }
    let args: (string)[] = [];
    if ((input.slice(pos) !== "v")) {
        for (; (pos < input.length); (pos = ((pos + 1) | 0))) {
            let type: string = ((value2: number) => { if ((value2 === 105)) return "int"; if ((value2 === 99)) return "char"; if ((value2 === 102)) return "float"; if (true) return ""; throw new Error("Switch expression has no matching arm"); })(input.charCodeAt(pos));
            if ((type.length === 0)) {
                return "invalid";
            }
            args.push(type);
        }
    }
    return (((Array.from(components).join("::") + "(") + Array.from(args).join(",")) + ")");
}

const Examples: ([string, string])[] = [["_Z4funcv", "func()"], ["_ZN3Foo3barEic", "Foo::bar(int,char)"], ["_ZN1a1b1cEf", "a::b::c(float)"], ["_Z5x", "invalid"], ["_ZN3Foo", "invalid"], ["_Z4funcx", "invalid"], ["unknown", "invalid"]];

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
