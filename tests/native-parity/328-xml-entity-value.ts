import { cycleChecksum, hashCodeUnits } from "./support/inputs.ts";
import { readXml } from "./support/xml.ts";

function run(text: string): number {
    let value = "";
    for (const event of readXml(text)) if (event.kind === "text") value += event.text;
    return hashCodeUnits(value);
}

const fixtures = ["<value>a&amp;b</value>", "<value>&lt;label&gt;</value>", "<value>&quot;x&apos;y&quot;</value>",
    "<value>&#65;bc&#x21;</value>", "<value>raw</value>"];
console.log(cycleChecksum(fixtures, 1024, run));
