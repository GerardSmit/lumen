import * as _dotnetParsing from "./support/parsing.ts";

const Marker: _dotnetParsing.Regex = new _dotnetParsing.Regex("\\A(?\u003Cmarker\u003E[\u002B*-]|[0-9]{1,9}[.)])(?\u003Cspacing\u003E \u002B)(?\u003Cbody\u003E.*)\\z");

function Project(input: string): string {
    let result: _dotnetParsing.Match = Marker.Match(input);
    if ((!result.Success)) {
        return "invalid";
    }
    let marker: string = result.Groups["marker"].Value;
    let padding: number = result.Groups["spacing"].Length;
    let content: string = result.Groups["body"].Value;
    let used: number = ((padding <= 4) ? padding : 1);
    return ("" + marker + ":" + String(((marker.length + used) | 0)) + ":" + String.fromCharCode(32).repeat(((padding - used) | 0)) + content);
}

const Examples: ([string, string])[] = [["- item", "-:2:item"], ["10.  nested", "10.:5:nested"], ["1) text", "1):3:text"], ["*     code", "*:2:    code"], ["123456789. a", "123456789.:11:a"], ["1234567890. a", "invalid"], ["-no-space", "invalid"], [".", "invalid"]];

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
