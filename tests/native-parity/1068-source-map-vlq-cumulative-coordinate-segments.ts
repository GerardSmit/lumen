import * as _dotnetText from "./support/text.ts";

function* codeUnits(text: string): Iterable<number> {
    for (let i = 0; i < text.length; i++) yield text.charCodeAt(i);
}

const Alphabet: string = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789\u002B/";

function Project(input: string): string {
    let priorSource: number = 0;
    let priorLine: number = 0;
    let priorColumn: number = 0;
    let output: (string)[] = [];
    for (const line of _dotnetText.split(input, 59, 0)) {
        let generated: number = 0;
        let segments: (string)[] = [];
        for (const segment of _dotnetText.split(line, 44, 1)) {
            let deltas: (number)[] = [];
            let field: number = 0;
            let shift: number = 0;
            for (const ch of codeUnits(segment)) {
                let digit: number = Alphabet.indexOf(String.fromCharCode(ch));
                (field = ((field | (((((digit & 31) | 0)) << shift) | 0)) | 0));
                if (((((digit & 32) | 0)) !== 0)) {
                    (shift = ((shift + 5) | 0));
                    continue;
                }
                deltas.push((((((field & 1) | 0)) !== 0) ? ((-(((field >> 1) | 0))) | 0) : ((field >> 1) | 0)));
                (field = (shift = 0));
            }
            (generated = ((generated + deltas[0]) | 0));
            if ((deltas.length === 1)) {
                segments.push(("" + String(generated)));
            }
            else {
                (priorSource = ((priorSource + deltas[1]) | 0));
                (priorLine = ((priorLine + deltas[2]) | 0));
                (priorColumn = ((priorColumn + deltas[3]) | 0));
                segments.push(("" + String(generated) + ":" + String(priorSource) + ":" + String(priorLine) + ":" + String(priorColumn)));
            }
        }
        output.push(Array.from(segments).join(","));
    }
    return Array.from(output).join(";");
}

const Examples: ([string, string])[] = [["AAAI,CCCD;EADC", "0:0:0:4,1:1:1:3;2:1:0:4"], ["E,C;G", "2,3;3"], ["gBAAA", "16:0:0:0"], [";C;;", ";1;;"], ["", ""]];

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
