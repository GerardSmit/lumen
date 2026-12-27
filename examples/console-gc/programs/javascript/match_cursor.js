const re = /(?<=a)(?<digit>\d)/dgi;
re.lastIndex = 2;
const it = 'a0A1a2'.matchAll(re);
re.lastIndex = 6;
const first = it.next().value;
const rest = [...it];
console.log([first[0], first.index, first.groups.digit, first.indices[1].join('-'), rest[0].index, re.lastIndex, it.next().done].join(','));
delete first.input;
first.extra = 7;
first.input = 'later';
console.log([first.index, first.input, first.extra, rest[0].input].join(','));
console.log([...'a😀b'.matchAll(/(?:)/gu)].map(m => m.index).join(','));
const sticky = /\d/gy;
sticky.lastIndex = 1;
console.log([...'a12b3'.matchAll(sticky)].map(m => m[0]).join(','));
try { 'xx'.matchAll(/x/); } catch (e) { console.log(e.name); }
