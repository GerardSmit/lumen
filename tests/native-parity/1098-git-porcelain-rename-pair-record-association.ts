import * as _dotnetText from "./support/text.ts";

function Project(input: string): string {
    let records: (string)[] = _dotnetText.split(input, 30, 1);
    let results: (string)[] = [];
    for (let i: number = 0; (i < records.length); (i = ((i + 1) | 0))) {
        let row: string = records[i];
        if (((row.length < 4) || (row.charCodeAt(2) !== 32))) {
            return "invalid";
        }
        let status: string = row.slice(0, 2).replaceAll(String.fromCharCode(32), () => String.fromCharCode(95));
        let target: string = row.slice(3);
        if (((value1: number) => ((value1 === 82) || (value1 === 67)))(row.charCodeAt(0))) {
            if (((i = ((i + 1) | 0)) === records.length)) {
                return "invalid";
            }
            results.push(((((status + ":") + records[i]) + "\u003E") + target));
        }
        else {
            results.push(((status + ":") + target));
        }
    }
    return Array.from(results).join("|");
}

const Examples: ([string, string])[] = [["R  new name\u001Eold name\u001E M other\u001E", "R_:old name\u003Enew name|_M:other"], ["?? a b\u001EA  file\u001E", "??:a b|A_:file"], ["C  twin\u001Eoriginal", "C_:original\u003Etwin"], ["R  new", "invalid"], ["x", "invalid"], ["", ""]];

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
