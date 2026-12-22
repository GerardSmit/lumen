import { cycleChecksum } from "./support/inputs.ts";
import { split, compareOrdinal } from "./support/text.ts";
import { parseInt32 } from "./support/parsing.ts";

function compare(left: string, right: string): number {
    const a = split(left, "-", 0, 2);
    const b = split(right, "-", 0, 2);
    const av = a[0].split(".").map(x => parseInt32(x, true));
    const bv = b[0].split(".").map(x => parseInt32(x, true));
    for (let i = 0; i < 4; i++) {
        const delta = (av[i] ?? -1) - (bv[i] ?? -1);
        if (delta !== 0) return delta;
    }
    if (a.length !== 2 || b.length !== 2) return b.length - a.length;
    const aTag = a[1].split(".");
    const bTag = b[1].split(".");
    const order = compareOrdinal(aTag[0], bTag[0]);
    return order !== 0 ? order : parseInt32(aTag[1], true) - parseInt32(bTag[1], true);
}

function run(text: string): number {
    const [left, right] = text.split(";");
    return Math.sign(compare(left, right)) + 1;
}

const fixtures = ["2.1.0;2.2.0", "1.0.0-rc.11;1.0.0-rc.2", "1.2.4;1.2.4-beta.2",
    "2.11.65;2.11.65", "1.2.3-beta.1;1.2.3-rc.1"];
console.log(cycleChecksum(fixtures, 1024, run));
