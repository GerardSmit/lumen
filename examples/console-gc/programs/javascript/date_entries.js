const date = new Date(42);
console.log(Object.entries(date).length);
date.t = 'user';
const copy = new Date(date);
date.setTime(73);
console.log([date.getTime(), copy.getTime(), Object.keys(date).join(), date.t].join('|'));
