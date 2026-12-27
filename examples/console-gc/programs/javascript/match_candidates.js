const input = 'cat! 12cat? 3cat!';
console.log([input.search(/\d+cat!/), '01212'.match(/\d+12/)[0], 'aneed! xbneed!'.search(/(?<=x)[ab]need(?=!)/)].join(','));
console.log(['ok 😀xok'.search(/.{2}ok\b/u), 'xKk'.match(/[k]+/iu)[0], '--c'.search(/[abc]/)].join(','));
const at = /\d+/y;
console.log(at.test('a23'));
at.lastIndex = 1;
console.log([at.exec('a23')[0], at.lastIndex].join(','));
