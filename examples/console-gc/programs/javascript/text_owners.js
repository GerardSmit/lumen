let value = 'start-', saved;
for (let i = 0; i < 80; i++) {
  if (i === 40) saved = value;
  value += i + ':' + (i % 2 ? 'é' : 'x');
}
console.log([value.length, saved.length, value.slice(-8), saved.slice(-8)].join(','));
const other = value;
value += value + 1 + '!';
console.log([value.length, other === value.slice(0, other.length), value.slice(-6)].join(','));
let ends = 'a long prefix ' + '\ud83d';
ends += '\ude00' + 7 + '!';
console.log(ends);
