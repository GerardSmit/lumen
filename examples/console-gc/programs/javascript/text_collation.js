// The order of texts for people: letters before their case and marks, punctuation first.
const texts = ["b", "a", "C", "B", "é", "e", "f", "Z", "item10", "item2", "_x", "1", " ", "ä", "A", "-", "co-op", "coop", "$", "a b", "ab", "résumé", "resume", "Resume"];
console.log(texts.slice().sort((a, b) => a.localeCompare(b)).join("|"));
const punctuation = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~09azAZ";
console.log([...punctuation].sort((a, b) => a.localeCompare(b)).join(""));
console.log(["a".localeCompare("B"), "a".localeCompare("A"), "A".localeCompare("a"), "résumé".localeCompare("resume"), "a".localeCompare("a"),
  "".localeCompare("a"), "co-op".localeCompare("coop")].join(" "));
console.log(["a".localeCompare("b", "de"), "ä".localeCompare("z", "de"), "a".localeCompare("A", undefined, { sensitivity: "base" }),
  "é".localeCompare("e", undefined, { sensitivity: "base" }), "é".localeCompare("e", undefined, { sensitivity: "accent" }),
  "a".localeCompare("A", undefined, { sensitivity: "case" }), "a10".localeCompare("a2", undefined, { numeric: true }),
  "a10".localeCompare("a2"), "a".localeCompare("A", undefined, { caseFirst: "upper" }), "a-b".localeCompare("ab", undefined, { ignorePunctuation: true })].join(" "));
console.log(["1".localeCompare(1), "undefined".localeCompare(), "null".localeCompare(null)].join(" "));
