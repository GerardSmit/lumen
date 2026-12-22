let reads = 0, calls = 0;
function property(a, k) { return a[k]?.kind; }
function pair(a) { return a.value?.kind; }
const thing = { kind: "oak" };
const item = { get kind() { ++calls; return calls % 2 ? "fruit" : null; } };
const a = [null, thing, 0, item, undefined, { kind: "log" }];
Object.defineProperty(a, 2, { get() { ++reads; return reads % 2 === 0 ? item : undefined; } });
const result = [];
for (let i = 0; i < 80; ++i) {
    const k = i % (a.length + 1);
    result.push(property(a, k), pair({ value: a[k] }));
    if (i === 40) Object.defineProperty(thing, "kind", { get() { calls += 3; return calls; } });
}
const held = { value: {kind: {value: 7}} };
held.value = pair(held);
console.log(JSON.stringify([result, calls, reads, held]));
