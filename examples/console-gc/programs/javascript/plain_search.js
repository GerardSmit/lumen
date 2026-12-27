function search(hay, needle) {
    return hay.indexOf(needle) + ":" + hay.startsWith(needle) + ":" +
        hay.endsWith(needle) + ":" + hay.includes(needle);
}
console.log(search("🙂abcédef", "a"));
console.log(search("ab", ""));
console.log(search("abc", "x"));
console.log(search("123", 3));
console.log(search("abcdef", { toString() { return "ab"; } }));
const obj = { indexOf(x) { return x + 1; }, startsWith() { return 7; },
    endsWith() { return 8; }, includes() { return 9; } };
console.log(search(obj, 20));
console.log("bananas".indexOf("a", 3) + ":" + "bananas".startsWith("a", 1));
