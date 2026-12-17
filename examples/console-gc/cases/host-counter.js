// Match the hosted reference and prove that the LLVM module ran.
function step(x) { return x * 3 + 1; }
let sum = 0;
for (let i = 0; i < 64; ++i) sum += step(i);
console.log(sum);
