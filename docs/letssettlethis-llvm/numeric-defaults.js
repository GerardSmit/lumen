// A missing numeric field is common. An unexpected value must take
// ordinary JavaScript coercion, including any observable user code.
function enough(box, k, n) {
  return n > (box[k] ?? -4.25);
}
let hits = 0, reads = 0, coercions = 0;
const row = { amount: 5 };
for (let i = 0; i < 96; i++) {
  if (i === 8) row.amount = undefined;
  if (i === 15) row.amount = null;
  if (i === 27) row.amount = "10";
  if (i === 31) row.amount = false;
  if (i === 35) row.amount = { valueOf() { coercions++; return 0; } };
  if (i === 39) delete row.amount;
  if (i === 45) Object.defineProperty(row, "amount", {
    configurable: true, get() { ++reads; return reads % 3 === 1 ? null : 11; }
  });
  hits += enough(row, "amount", i % 12) ? 1 : 0;
}
console.log(JSON.stringify([hits, reads, coercions]));
