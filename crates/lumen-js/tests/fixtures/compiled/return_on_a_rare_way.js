let state = 1, fs = [], out = [], steps = 0;
function r(n) { state = (Math.imul(state, 1103515245) + 12345) >>> 0; return (state >>> 16) % n; }
function go(f, k) {
  try {
    got = f(k);
  } catch (e) { got = 'threw ' + (e instanceof Error ? e.name : value(e, 0)); }
}
function f0(p, q = 5) {
}
function f1(p, q = 5) {
}
function f2(p, q = 5) {
}
function f3(p, q = 5) {
}
function f4(p, q = 5) {
}
function f5(p, q = 5) {
  var v = 1, w, f;
  L1: for (let x3 of [(w * 3 + 1) % 97, 13, 3]) {
      try {
            let l9 = l0;
            return;
      } finally {
        if (r(2)) break L1;
      }
  }
  try {
      try {
        let n44 = 0;
        L43: do {
          try {
            fs.push(() => [l41, q]);
          } catch (e46) {
          }
        } while (n44++ < 2);
      } finally {
          try {
            throw (r(2) ? l54 : p);
          } catch {
          }
      }
    while (n111++ < 4) {
    }
  } catch (e135) {
    for (let x165 of [38, (r(2) ? w : w), 3]) {
      try {
        L174: switch (r(4)) {
          default:
            r(2) ? ((fs.push(function () { if (r(2)) return e135; return () => [e135, e135]; })), (f = function (n) { return n > 0 && typeof f === 'function' ? f(n - 1) : [l167, v]; })) : (fs.push(() => () => [p, l167]));
        }
      } catch (e175) {
      }
    }
      try {
        void ((w = w), (r(2) ? (f = function (n) { return n > 0 && typeof f === 'function' ? f(n - 1) : [l138, q]; }) : (fs.push(() => [l138, v]))));
      } catch (e141) {
      }
  }
}
for (const f of [f0, f1, f2, f3, f4, f5]) for (let k = 0; k < 60; k++) go(f, k);
console.log([steps, fs.length, state].join(" "));
