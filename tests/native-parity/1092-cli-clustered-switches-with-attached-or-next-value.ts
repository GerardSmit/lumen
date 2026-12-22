import * as _dotnetText from "./support/text.ts";

function Project(input: string): string {
    let args: (string)[] = _dotnetText.split(input, 124, 1);
    let result: (string)[] = [];
    let options: boolean = true;
    for (let i: number = 0; (i < args.length); (i = ((i + 1) | 0))) {
        let item: string = args[i];
        if ((options && (item === "--"))) {
            (options = false);
            continue;
        }
        if ((((!options) || (item === "-")) || (!item.startsWith(String.fromCharCode(45))))) {
            result.push(("=" + item));
            continue;
        }
        for (let k: number = 1; (k < item.length); (k = ((k + 1) | 0))) {
            if (((value1: number) => ((value1 === 97) || (value1 === 98)))(item.charCodeAt(k))) {
                result.push(String.fromCharCode(item.charCodeAt(k)));
            }
            else {
                if ((item.charCodeAt(k) === 111)) {
                    if ((((k + 1) | 0) < item.length)) {
                        result.push(("o:" + item.slice((((k + 1) | 0)))));
                    }
                    else {
                        if (((i = ((i + 1) | 0)) < args.length)) {
                            result.push(("o:" + args[i]));
                        }
                        else {
                            return "invalid";
                        }
                    }
                    break;
                }
                else {
                    return "invalid";
                }
            }
        }
    }
    return Array.from(result).join(",");
}

const Examples: ([string, string])[] = [["-aboout|-a|name", "a,b,o:out,a,=name"], ["-o|value|--|-ab", "o:value,=-ab"], ["-|file|-b", "=-,=file,b"], ["-o", "invalid"], ["-c", "invalid"], ["--|-o", "=-o"], ["", ""]];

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
