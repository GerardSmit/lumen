// Functions of one text that differ only in the scope they were made in, each run often enough to be compiled for.
var out = [];
function Holder(name, run) { this.name = name; this.run = run; }
var A = 0, B = 0, C = 0;
var all = [new Holder('a', function () { A++; }), new Holder('b', function () { B++; }), new Holder('c', function () { C++; })];
function Suite() {}
Suite.prototype.one = function (holder, rounds) {
  function measure(data) {
    var n;
    for (n = 0; n < rounds; n++) { holder.run(); }
    if (data != null) { data.runs += n; data.name = holder.name; }
    return holder.name;
  }
  var data = { runs: 0, name: '' };
  return measure(data) + measure(null) + data.runs + data.name;
};
var s = new Suite();
for (var round = 0; round < 6; round++) for (var k = 0; k < all.length; k++) out.push(s.one(all[k], round < 2 ? 5 : 3000) + ' ' + A + ' ' + B + ' ' + C);
function maker(text) { return eval('(function (x) { function inner(n) { var t = ""; for (var i = 0; i < n; i++) t = x + i; return t + x; } return inner; })')(text); }
for (var r = 0; r < 5; r++) { var f = maker('p' + r), g = maker('q' + r); out.push(f(4000) + g(4000) + f(10) + g(10)); }
console.log(out.join('\n'));
