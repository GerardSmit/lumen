function collect() { return arguments; }
const a = collect(3, 5);
console.log([a.length, Object.keys(a).join(':'), [...a].join(':')].join('|'));
