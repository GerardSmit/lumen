import { cycleChecksum } from "./support/inputs.ts";
import { readXml } from "./support/xml.ts";

function run(text: string): number {
    const active: Map<string, string>[] = [];
    let sum = 0;
    for (const event of readXml(text)) {
        if (event.kind === "text") continue;
        if (event.kind === "end") {
            active.pop();
            continue;
        }
        const namespaces = new Map(active[active.length - 1]);
        for (const [key, value] of event.attributes) {
            if (key === "xmlns") namespaces.set("", value);
            else if (key.startsWith("xmlns:")) namespaces.set(key.slice(6), value);
        }
        if (event.depth === 1 && event.name === "node" && !namespaces.get("")) {
            for (const [key, value] of event.attributes) {
                const colon = key.indexOf(":");
                if (colon >= 0 && key.slice(colon + 1) === "size" && namespaces.get(key.slice(0, colon)) === "urn:scene") {
                    sum = (sum + Number(value)) >>> 0;
                }
            }
        }
        if (!event.empty) active.push(namespaces);
    }
    return sum;
}

const fixtures = [
    '<world xmlns:s="urn:scene"><node s:size="20"/><node s:size="30" size="999"/></world>',
    "<world xmlns:other='urn:scene' xmlns:s='urn:physics'><node s:size='700' other:size='29'/><node size='99'/></world>",
    '<world xmlns:s="urn:scene"><node xmlns:s="urn:physics" s:size="650"/><node s:size="11"/><node local:size = \'17\' xmlns:local=\'urn:scene\'/></world>',
    '<world xmlns="urn:world" xmlns:s="urn:scene"><node s:size="540"/><node xmlns="" s:size="103"/><s:node s:size="20"/></world>',
    '<world xmlns:s="urn:scene"><group><node s:size="505"/></group><node note="x > y" s:size="4">label</node></world>',
    '<world xmlns:s="urn:scene"/>',
    '<world xmlns:s="urn:scene"><node s:size="0"/><node s:size="1024"/></world>',
];

console.log(cycleChecksum(fixtures, 1024, run));
