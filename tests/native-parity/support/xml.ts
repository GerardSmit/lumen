type XmlEvent = { kind: "text"; text: string } | { kind: "end"; name: string; depth: number } |
    { kind: "start"; name: string; depth: number; empty: boolean; attributes: [string, string][] };

function decodeEntities(text: string): string {
    return text.replace(/&(#x[0-9a-f]+|#[0-9]+|[a-z]+);/gi, (_, entity: string) => {
        if (entity.startsWith("#x")) return String.fromCodePoint(Number.parseInt(entity.slice(2), 16));
        if (entity.startsWith("#")) return String.fromCodePoint(Number.parseInt(entity.slice(1), 10));
        switch (entity) {
            case "amp": return "&";
            case "lt": return "<";
            case "gt": return ">";
            case "quot": return '"';
            case "apos": return "'";
            default: throw new Error("Unrecognized XML entity");
        }
    });
}

export function* readXml(xml: string): Iterable<XmlEvent> {
    const stack: string[] = [];
    let index = 0;
    while (index < xml.length) {
        if (xml[index] !== "<") {
            const next = xml.indexOf("<", index);
            const end = next < 0 ? xml.length : next;
            yield { kind: "text", text: decodeEntities(xml.slice(index, end)) };
            index = end;
            continue;
        }
        if (xml.startsWith("<!--", index) || xml.startsWith("<?", index)) {
            const endMarker = xml.startsWith("<!--", index) ? "-->" : "?>";
            const end = xml.indexOf(endMarker, index + 2);
            if (end < 0) throw new Error("Unterminated XML markup");
            index = end + endMarker.length;
            continue;
        }
        if (xml.startsWith("<![CDATA[", index)) {
            const end = xml.indexOf("]]>", index + 9);
            if (end < 0) throw new Error("Unterminated CDATA section");
            yield { kind: "text", text: xml.slice(index + 9, end) };
            index = end + 3;
            continue;
        }
        let close = index + 1;
        let quote = "";
        for (; close < xml.length; close++) {
            const character = xml[close];
            if (quote !== "") {
                if (character === quote) quote = "";
            } else if (character === '"' || character === "'") {
                quote = character;
            } else if (character === ">") {
                break;
            }
        }
        if (close === xml.length) throw new Error("Unterminated XML element");
        const content = xml.slice(index + 1, close).trim();
        index = close + 1;
        if (content.startsWith("/")) {
            const name = content.slice(1);
            if (name !== stack.pop()) throw new Error("Mismatched XML end tag");
            yield { kind: "end", name, depth: stack.length };
            continue;
        }
        const name = /^[\w:.-]+/.exec(content)?.[0];
        if (name === undefined) throw new Error("Invalid XML element name");
        const empty = content.endsWith("/");
        const attributes: [string, string][] = [];
        for (const match of content.slice(name.length).matchAll(/([\w:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g)) {
            attributes.push([match[1], decodeEntities(match[2] ?? match[3])]);
        }
        yield { kind: "start", name, depth: stack.length, empty, attributes };
        if (!empty) stack.push(name);
    }
    if (stack.length > 0) throw new Error("Unclosed XML element");
}
