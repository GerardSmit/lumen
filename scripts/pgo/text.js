// A tokenizer, a recursive-descent parser and an evaluator, JSON, regular expressions, strings.
const source = `let total = 0; let i = 0; while (i < 200) { if (i % 3 == 0) { total = total + i * 2; } else { total = total - (i + 1) / 2; } i = i + 1; } total`;
const isDigit = (c) => c >= '0' && c <= '9';
const isWord = (c) => (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c === '_';
function tokenize(text) {
  const out = [];
  let i = 0;
  while (i < text.length) {
    const c = text[i];
    if (c === ' ' || c === '\n') { i++; continue; }
    let j = i;
    if (isDigit(c)) { while (j < text.length && (isDigit(text[j]) || text[j] === '.')) j++; out.push({ kind: 'number', text: text.slice(i, j), value: Number(text.slice(i, j)) }); }
    else if (isWord(c)) { while (j < text.length && isWord(text[j])) j++; const w = text.slice(i, j); out.push({ kind: w === 'let' || w === 'while' || w === 'if' || w === 'else' ? 'keyword' : 'name', text: w }); }
    else { j = i + (text[i + 1] === '=' && '=<>!'.includes(c) ? 2 : 1); out.push({ kind: 'op', text: text.slice(i, j) }); }
    i = j;
  }
  return out;
}
const levels = { '==': 1, '<': 2, '>': 2, '+': 3, '-': 3, '*': 4, '/': 4, '%': 4 };
class Parser {
  constructor(tokens) { this.tokens = tokens; this.at = 0; }
  peek() { return this.at < this.tokens.length ? this.tokens[this.at].text : ''; }
  next() { return this.tokens[this.at++]; }
  expect(text) { const t = this.next(); if (!t || t.text !== text) throw new SyntaxError(`expected ${text}`); }
  program() { const body = []; while (this.at < this.tokens.length && this.peek() !== '}') body.push(this.statement()); return { type: 'block', body }; }
  block() { this.expect('{'); const b = this.program(); this.expect('}'); return b; }
  statement() {
    const t = this.peek();
    if (t === 'let') { this.next(); const name = this.next().text; this.expect('='); const value = this.expression(0); this.expect(';'); return { type: 'set', name, value }; }
    if (t === 'while') { this.next(); this.expect('('); const test = this.expression(0); this.expect(')'); return { type: 'while', test, body: this.block() }; }
    if (t === 'if') {
      this.next(); this.expect('('); const test = this.expression(0); this.expect(')');
      const then = this.block(); let other = null;
      if (this.peek() === 'else') { this.next(); other = this.block(); }
      return { type: 'if', test, then, other };
    }
    const value = this.expression(0);
    if (this.peek() === '=') { this.next(); const to = this.expression(0); this.expect(';'); return { type: 'set', name: value.name, value: to }; }
    if (this.peek() === ';') this.next();
    return { type: 'expression', value };
  }
  expression(level) {
    let left = this.unary();
    for (let l = levels[this.peek()]; l !== undefined && l > level; l = levels[this.peek()]) { const op = this.next().text; left = { type: 'binary', op, left, right: this.expression(l) }; }
    return left;
  }
  unary() {
    const t = this.next();
    if (t.text === '(') { const e = this.expression(0); this.expect(')'); return e; }
    return t.kind === 'number' ? { type: 'number', value: t.value } : { type: 'name', name: t.text };
  }
}
function run(node, scope) {
  switch (node.type) {
    case 'block': { let last; for (const s of node.body) last = run(s, scope); return last; }
    case 'set': { const v = run(node.value, scope); scope.set(node.name, v); return v; }
    case 'while': while (run(node.test, scope)) run(node.body, scope); return undefined;
    case 'if': return run(node.test, scope) ? run(node.then, scope) : node.other && run(node.other, scope);
    case 'expression': return run(node.value, scope);
    case 'number': return node.value;
    case 'name': return scope.get(node.name);
    default: {
      const a = run(node.left, scope), b = run(node.right, scope);
      switch (node.op) { case '+': return a + b; case '-': return a - b; case '*': return a * b; case '/': return a / b; case '%': return a % b; case '<': return a < b; case '>': return a > b; default: return a === b; }
    }
  }
}
let value = 0, tokens = 0;
for (let i = 0; i < 120; i++) { const t = tokenize(source); tokens += t.length; value += run(new Parser(t).program(), new Map()); }
const records = [];
for (let i = 0; i < 1500; i++) records.push({ id: i, name: `item ${i}`, tags: ['a' + (i % 7), 'b' + (i % 11)], size: { w: i * 1.5, h: i / 3 }, on: i % 2 === 0, none: null });
let length = 0;
for (let i = 0; i < 12; i++) { const s = JSON.stringify(records); length += s.length; const back = JSON.parse(s); length += back[i].name.length; }
const words = 'the quick brown fox jumps over the lazy dog and runs away from 3 angry bears at 10:45'.split(' ');
const counts = new Map();
let joined = '';
for (let i = 0; i < 30000; i++) {
  const w = words[(i * 7) % words.length];
  counts.set(w, (counts.get(w) ?? 0) + 1);
  if (i % 100 === 0) joined += w.toUpperCase() + ' ' + w.padStart(8, '.') + ',';
}
let hits = 0;
for (let i = 0; i < 400; i++) { hits += joined.replace(/([A-Z]+) \.*/g, '$1-').length; hits += (joined.match(/\d+:\d+/g) || []).length; hits += joined.indexOf('BEARS', i * 10); }
const chars = [];
for (let i = 0; i < 60000; i++) chars.push(String.fromCharCode(97 + ((i * 17) % 26)));
let hash = 0;
const long = chars.join('');
for (let i = 0; i < long.length; i++) hash = (hash * 33 + long.charCodeAt(i)) | 0;
console.log('text', value, tokens, length, [...counts].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1)).slice(0, 3).join(), hits, hash);
