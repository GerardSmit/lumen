import { cycleChecksum } from "./support/inputs.ts";
import { readXml } from "./support/xml.ts";

function run(text: string): number {
    let result = 0;
    for (const event of readXml(text)) {
        if (event.kind === "start") result = (Math.imul(result, 31) + event.depth + 1) >>> 0;
    }
    return result;
}

const fixtures = ['<scene><node name="leaf"/><mesh><parts><surface/></parts></mesh></scene>',
    "<a><b><c></c></b><d/></a>", "<self/>", "<item>text<sub>more</sub></item>"];
console.log(cycleChecksum(fixtures, 1024, run));
