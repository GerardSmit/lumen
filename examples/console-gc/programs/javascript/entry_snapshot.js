const record = { first: 1, second: 2, third: { value: 3 } };
let seen = "";
for (const [key, value] of Object.entries(record)) {
    if (key === "first") {
        delete record.second;
        record.third.value = 4;
        record.fourth = 5;
    }
    seen += key + ":" + (key === "third" ? value.value : value) + " ";
}
console.log(seen + Object.keys(record).join(","));
const kept = Object.entries(record);
kept[0][1] = 9;
console.log(kept[0][1] + ":" + record.first);
let reads = 0;
const mixed = { a: 10, get b() { reads++; return 11; }, 5: 12, 2: 13 };
for (const [key, value] of Object.entries(mixed)) {
    console.log(key + ":" + value + ":" + reads);
    if (key === "a") break;
}
