export function uriOrigin(text: string): { Host: string; Port: number } {
    const url = new URL(text);
    const port = url.port === "" ? url.protocol === "https:" ? 443 : url.protocol === "http:" ? 80 : -1 : Number(url.port);
    return { Host: url.hostname, Port: port };
}

export function mailbox(text: string): { DisplayName: string; User: string; Host: string } {
    const angle = text.lastIndexOf("<");
    const closing = text.lastIndexOf(">");
    let display = angle >= 0 ? text.slice(0, angle).trim() : "";
    if (display.startsWith('"') && display.endsWith('"')) display = display.slice(1, -1).replace(/\\(.)/g, "$1");
    const address = (angle >= 0 ? text.slice(angle + 1, closing) : text).trim();
    const at = address.lastIndexOf("@");
    if (at <= 0 || at === address.length - 1) throw new RangeError("Invalid mailbox");
    return { DisplayName: display, User: address.slice(0, at), Host: address.slice(at + 1) };
}

function ipv4(address: string): Uint8Array {
    const parts = address.split(".");
    if (parts.length !== 4 || parts.some(part => !/^[0-9]+$/.test(part) || Number(part) > 255)) {
        throw new RangeError("Invalid IPv4 address");
    }
    return Uint8Array.from(parts, Number);
}

export function ipBytes(address: string): Uint8Array {
    if (!address.includes(":")) return ipv4(address);
    address = address.split("%", 1)[0];
    if (address.includes(".")) {
        const tail = address.lastIndexOf(":");
        const bytes = ipv4(address.slice(tail + 1));
        address = address.slice(0, tail + 1) + ((bytes[0] << 8) | bytes[1]).toString(16) + ":" +
            ((bytes[2] << 8) | bytes[3]).toString(16);
    }
    const halves = address.split("::");
    if (halves.length > 2) throw new RangeError("Invalid IPv6 compression");
    const left = halves[0] === "" ? [] : halves[0].split(":");
    const right = halves.length === 2 && halves[1] !== "" ? halves[1].split(":") : [];
    if (halves.length === 2 ? left.length + right.length >= 8 : left.length !== 8) {
        throw new RangeError("Invalid IPv6 length");
    }
    const words = [...left, ...Array(8 - left.length - right.length).fill("0"), ...right];
    const result = new Uint8Array(16);
    for (let i = 0; i < words.length; i++) {
        if (!/^[0-9a-f]{1,4}$/i.test(words[i])) throw new RangeError("Invalid IPv6 word");
        const word = Number.parseInt(words[i], 16);
        result[i * 2] = word >>> 8;
        result[i * 2 + 1] = word & 255;
    }
    return result;
}
