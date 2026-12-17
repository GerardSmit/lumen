const s = 'a\u{1F600}b';
console.log(s.length, [...s].length, s.codePointAt(1), s.charCodeAt(1), s.at(-1));
console.log(String.fromCodePoint(0x1F600) === '\u{1F600}', String.fromCharCode(72, 105));
console.log('ß'.toUpperCase(), 'İ'.toLowerCase().length, 'ǅ'.toLowerCase());
console.log('é'.normalize('NFC').length, 'é'.normalize('NFD').length);
console.log('abc'.padStart(6, '12'), 'abc'.padEnd(5, '-') + '|', 'x'.repeat(3));
console.log('  trim \n'.trim() + '|', ' a '.trimStart() + '|', ' a '.trimEnd() + '|');
console.log('a-b-c'.replaceAll('-', '+'), 'a-b-c'.split('-', 2).join('|'), 'abcdef'.slice(-3, -1), 'abcdef'.substring(4, 1));
console.log('abc'.localeCompare('abd'), ['b', 'a', 'C'].sort().join(''), 'Straße'.indexOf('ß'));
console.log('\ud800'.isWellFormed(), 'ok'.isWellFormed(), '\ud800x'.toWellFormed().charCodeAt(0));
console.log('abc'.includes('bc'), 'abc'.startsWith('b', 1), 'abc'.endsWith('b', 2));
console.log(encodeURIComponent('a b&c/é'), decodeURIComponent('%E2%82%AC'), encodeURI('http://x/a b'));
console.log([...'héllo'].map((c) => c.charCodeAt(0)).join(','));
console.log('x'.concat(1, null), 'abc'[1], 'abc'.charAt(5) === '', `a${'\t'}b`.length);
console.log(JSON.stringify(' 😀"\\'));
console.log('a\u0000b'.length, 'tab\there'.split('\t').length);
