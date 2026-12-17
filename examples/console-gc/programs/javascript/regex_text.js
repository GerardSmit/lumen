const log = 'GET /index.html 200\nPOST /api/items 201\nGET /missing 404\nGET /about 200';
const lines = log.split('\n');
console.log(lines.length);

const re = /^(\w+) (\S+) (\d{3})$/;
for (const line of lines) {
  const m = re.exec(line);
  console.log(m[1], m[2], Number(m[3]) >= 400 ? 'bad' : 'ok');
}

console.log('2024-05-17'.replace(/(\d+)-(\d+)-(\d+)/, '$3/$2/$1'));
console.log('a1b22c333'.replace(/\d+/g, (d) => '<' + d.length + '>'));
console.log('x'.repeat(3).replace(/x/g, 'y'), 'aaa'.replace('a', 'b'), 'aaa'.replaceAll('a', 'b'));
console.log('one, two;three  four'.split(/[,; ]+/).join('|'));
console.log('abc'.split('').join('-'));
console.log(/colou?r/i.test('The COLOR red'), /^\d+$/.test('12a'));
console.log('The year 1999 and 2024'.match(/\d{4}/g).join(','));
console.log('no digits'.match(/\d/));
console.log('hello world'.search(/o/), 'hello'.search(/z/));
const all = [...'k1=v1;k2=v2'.matchAll(/(\w+)=(\w+)/g)].map((m) => m[1] + '>' + m[2]);
console.log(all.join(' '));
console.log('camelCaseToSnake'.replace(/[A-Z]/g, (c) => '_' + c.toLowerCase()));
const words = 'the quick brown fox'.split(' ').map((w) => w[0].toUpperCase() + w.slice(1));
console.log(words.join(' '));
