const out = [], log = (...a) => out.push(a.join(' '));
class Entry {
  constructor(title, value) { this.title = title; this.value = value; }
}
function record(kind, i) {
  const scale = kind === 'large' ? 3 : 1;
  return {width: i * scale, label: kind + i, owner: {id: i + 1}};
}
function item(kind, i) {
  return new Entry(kind + i, {id: i + 1});
}
function consume(kind, i) {
  const {label, owner} = record(kind, i);
  const {title, value} = item(kind, i);
  return [record(kind, i).width, label, owner.id, title, value.id].join('/');
}
function read(factory, i) {
  const {title, value} = factory('r', i);
  return title + ':' + value.id;
}
for (let i = 0; i < 80; ++i) {
  consume('small', i);
  read(item, i);
}
log(consume('large', 4), consume('small', 3));
let calls = 0;
const fallback = (kind, i) => ({
  get title() { ++calls; return kind + '!'; },
  get value() { ++calls; return {id: -i}; }
});
for (let i = 1; i <= 4; ++i) log(read(i < 3 ? item : fallback, i));
log(calls);
try { read(() => null, 1); } catch (e) { log(e.name); }
const saved = item('held', 9).value;
Object.defineProperty(Entry.prototype, 'title', {
  set(v) { this.label = v; },
  get() { ++calls; return this.label + '*'; }
});
log(consume('large', 2), calls, saved.id);
console.log(out.join('\n'));
