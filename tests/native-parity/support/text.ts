export function split(text: string, separator: number | string | ArrayLike<number | string>, options = 0, count = Infinity): string[] {
    if (count === 0) return [];
    const separators = typeof separator === "string" ? [separator] : typeof separator === "number" ?
        [String.fromCharCode(separator)] : Array.from(separator, s => typeof s === "number" ? String.fromCharCode(s) : s);
    const result: string[] = [];
    const trim = (options & 2) !== 0;
    const removeEmpty = (options & 1) !== 0;
    let start = 0;
    let at = 0;
    while (at < text.length && result.length < count - 1) {
        const delimiter = separators.find(s => s.length > 0 && text.startsWith(s, at));
        if (delimiter === undefined) {
            at++;
            continue;
        }
        let token = text.slice(start, at);
        if (trim) token = trimWhitespace(token);
        if (!removeEmpty || token.length > 0) result.push(token);
        start = at + delimiter.length;
        at = start;
    }
    let tail = text.slice(start);
    if (trim) tail = trimWhitespace(tail);
    if (!removeEmpty || tail.length > 0) result.push(tail);
    return result;
}

export function trimWhitespace(text: string): string {
    return text.replace(/^[\u0009-\u000D\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+|[\u0009-\u000D\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+$/g, "");
}

export function* lines(text: string): Iterable<string> {
    let start = 0;
    for (let i = 0; i < text.length; i++) {
        const ch = text.charCodeAt(i);
        if (ch !== 10 && ch !== 13) continue;
        yield text.slice(start, i);
        if (ch === 13 && text.charCodeAt(i + 1) === 10) i++;
        start = i + 1;
    }
    if (start < text.length) yield text.slice(start);
}

export function countChar(text: string, character: number): number {
    let count = 0;
    for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) === character) count++;
    return count;
}

export function compareOrdinal(a: string, b: string): number {
    const length = Math.min(a.length, b.length);
    for (let i = 0; i < length; i++) {
        const delta = a.charCodeAt(i) - b.charCodeAt(i);
        if (delta !== 0) return delta;
    }
    return a.length - b.length;
}

export function indexOfAny(text: string, units: ArrayLike<number>): number {
    for (let i = 0; i < text.length; i++) {
        const code = text.charCodeAt(i);
        for (let j = 0; j < units.length; j++) if (units[j] === code) return i;
    }
    return -1;
}

export function extension(path: string): string {
    for (let i = path.length - 1; i >= 0; i--) {
        const c = path[i];
        if (c === "/" || c === "\\") return "";
        if (c === ".") return i === path.length - 1 ? "" : path.slice(i);
    }
    return "";
}

export function htmlEncode(text: string): string {
    let result = "";
    for (const char of text) {
        const code = char.codePointAt(0)!;
        switch (char) {
            case "<": result += "&lt;"; break;
            case ">": result += "&gt;"; break;
            case "&": result += "&amp;"; break;
            case '"': result += "&quot;"; break;
            case "'": result += "&#39;"; break;
            default: result += code >= 160 && code <= 255 || code > 65535 ? "&#" + code + ";" : char;
        }
    }
    return result;
}

export function formEncode(text: string): string {
    let result = "";
    for (const byte of new TextEncoder().encode(text)) {
        if (byte === 32) {
            result += "+";
            continue;
        }
        const c = String.fromCharCode(byte);
        result += /^[A-Za-z0-9!()*._-]$/.test(c) ? c : "%" + byte.toString(16).toUpperCase().padStart(2, "0");
    }
    return result;
}
