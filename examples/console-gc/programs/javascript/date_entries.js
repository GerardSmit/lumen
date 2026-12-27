const date = new Date(42);
console.log(Object.entries(date).length);
const seen = [];
for (const k in date) if (Object.hasOwn(date, k)) seen.push(k);
const spread = { ...date }, assigned = Object.assign({}, date);
const cloned = typeof structuredClone === 'function' ? structuredClone(date) : {};
console.log([seen.length, Object.getOwnPropertyNames(date).length, Object.values(date).length,
  Object.hasOwn(spread, '\0time'), Object.hasOwn(assigned, '\0time'), Object.hasOwn(cloned, '\0time')].join('|'));
date.t = 'user';
const copy = new Date(date);
date.setTime(73);
console.log([date.getTime(), copy.getTime(), Object.keys(date).join(), date.t].join('|'));
// Disable the formatting hook so JSON walks the object's fields.
date.toJSON = null;
console.log(JSON.stringify(date));
console.log(JSON.stringify(date, ['\0time', 't']));
