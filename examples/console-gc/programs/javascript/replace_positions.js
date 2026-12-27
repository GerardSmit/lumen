const re = /(\d+)/g;
re.lastIndex = 8;
const seen = [];
const changed = 'a12b3c'.replace(re, (all, digits, at) => {
  seen.push(re.lastIndex, at);
  re.lastIndex = 42;
  return '[' + digits + ']';
});
console.log([changed, seen.join('/'), re.lastIndex].join(','));
try {
  '1a2'.replace(re, () => { const at = re.lastIndex; re.lastIndex = 9; throw 'at ' + at; });
} catch (e) { console.log(e + '/' + re.lastIndex); }
const sticky = /(?<x>é)/y;
sticky.lastIndex = 1;
console.log(['aéb'.replace(sticky, '($<x>$<absent>)'), sticky.lastIndex].join(','));
console.log(['aéb'.replace(sticky, 'x'), sticky.lastIndex].join(','));
console.log('😀x'.replace(/(?:)/gu, '-'));
try { 'aa'.replaceAll(/a/, 'b'); } catch (e) { console.log(e.name); }
