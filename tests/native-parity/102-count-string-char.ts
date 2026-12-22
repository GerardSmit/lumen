import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

function count<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): number { let n = 0; for (const item of source) if (test(item)) n++; return n; }

function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

function CountCharacter(text: string): number {
    return count(codeUnits(text), (c: number) => ((c === 47)));
}

function CountCharacterSpan(text: string): number {
    return _dotnetText.countChar(text.slice(), 47);
}

function main(): void {
    let samples: (string)[] = ["", "abc", "////", "/\u0000\u012F/\uD83D\uDE00/"];
    let expected: Int32Array = new Int32Array([0, 0, 4, 3]);
    for (let i: number = 0; (i < samples.length); (i = ((i + 1) | 0))) {
        if (((CountCharacter(samples[i]) !== expected[i]) || (CountCharacterSpan(samples[i]) !== expected[i]))) {
            throw new Error("Main returned " + 1);
        }
    }
    let buffer: Uint16Array = new Uint16Array(131103);
    let allMatches: string = String.fromCharCode(47).repeat(buffer.length);
    if (((CountCharacter(allMatches) !== buffer.length) || (CountCharacterSpan(allMatches) !== buffer.length))) {
        throw new Error("Main returned " + 1);
    }
    let state: number = 1987;
    for (let i: number = 0; (i < buffer.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (buffer[i] = (((((state >>> 29) >>> 0)) === 0) ? 47 : 303));
    }
    let text: string = fromCodeUnits(buffer);
    if ((CountCharacter(text) !== CountCharacterSpan(text))) {
        throw new Error("Main returned " + 1);
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 128); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt(CountCharacter(text)))));
    }
    console.log(String(checksum));
    return;
}

main();
