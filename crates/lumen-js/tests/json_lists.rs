//! `JSON.stringify` of arrays: ordinary ones, and those that only look it.

#[path = "support/tiers.rs"]
mod tiers;

const ONCE: &str = r#"[[],[1],[1,[2,[3]]],[[[]]]]
[
  [],
  [
    1,
    [
      2,
      []
    ]
  ],
  {},
  {
    "a": [],
    "b": [
      {}
    ]
  }
]
{"a":[null,null,null,null,0,1e+21,-7,10,1234567890123,0.5],"c":1}
[
--null,
--{
----"c": 2
--},
--{
----"a": 1
--}
]
["own2",[1,2]]
["named",[3]]
[[1,2],[3]]
[[1,null,3],[null,null]]
[[null,null,null,null,null,1,null,null]]
TypeError
[[1,{"a":2},null,null]]
[["x",2]]
[{"a":"all1"},"all1"]
"o"
[[0,"far",2]]
[[1,2]]
["proto"]
[[1,[2]],[1]]
[[2,[3,{"a":4,"b":5}]],6]
[[1,{"a":[3]}]]
[[1,2],{"a":1}]
[{"a":1,"b":2},{"a":1}]
[[1,[7],3]]
TypeError
[[3,"s",false,"1970-01-01T00:00:00.000Z"]]
1092
[9,10,99,100,4294967295,4294967296,9007199254740991,9007199254740992,9007199254740994,-1,-9,-10,100000000000000000000]"#;

#[test]
fn arrays_are_written_by_their_elements_unless_something_else_decides() {
    tiers::check(
        r#"(() => {
          const out = [];
          const say = (f) => { let r; try { r = f(); } catch (e) { r = e instanceof TypeError ? "TypeError" : String(e); } out.push(String(r)); };
          class Own extends Array { toJSON() { return "own" + this.length; } }
          class Plain extends Array {}
          for (let round = 0; round < 2; round++) {
            say(() => JSON.stringify([[], [1], [1, [2, [3]]], [[[]]]]));
            say(() => JSON.stringify([[], [1, [2, []]], {}, { a: [] , b: [{}] }], null, 2));
            say(() => JSON.stringify({ a: [undefined, () => 1, Symbol(), NaN, -0, 1e21, -7, 10, 1234567890123, 0.5], b: undefined, c: 1 }));
            say(() => JSON.stringify([undefined, { a: undefined, b: undefined, c: 2 }, { a: 1, b: undefined }], null, "--"));
            say(() => JSON.stringify([Own.of(1, 2), Plain.of(1, 2)]));
            say(() => { const l = [1, 2]; l.toJSON = () => "named"; return JSON.stringify([l, [3]]); });
            say(() => { const l = [1, 2]; l.extra = 5; return JSON.stringify([l, [3]]); });
            say(() => { const l = [1, , 3]; return JSON.stringify([l, [, ,]]); });
            say(() => { const l = []; l[5] = 1; l[70000] = 2; l.length = 8; return JSON.stringify([l]); });
            say(() => { const l = [1]; l.push([l]); return JSON.stringify(l); });
            say(() => { const l = [1, { get a() { l.length = 2; return l.length; } }, 3, 4]; return JSON.stringify([l]); });
            say(() => { const l = [{ toJSON() { l.push(9); return "x"; } }, 2]; return JSON.stringify([l]); });
            say(() => { const inner = [1]; const l = [{ get a() { Array.prototype.toJSON = function () { return "all" + this.length; }; return inner; } }, inner]; try { return JSON.stringify(l); } finally { delete Array.prototype.toJSON; } });
            say(() => { Object.prototype.toJSON = function () { return Array.isArray(this) ? this.length : "o"; }; try { return JSON.stringify({ a: [1, 2] }); } finally { delete Object.prototype.toJSON; } });
            say(() => { Array.prototype[1] = "far"; try { return JSON.stringify([[0, , 2]]); } finally { delete Array.prototype[1]; } });
            say(() => { const l = [1, 2]; Object.setPrototypeOf(l, null); return JSON.stringify([l]); });
            say(() => { const l = [1, 2]; Object.setPrototypeOf(l, { toJSON() { return "proto"; } }); return JSON.stringify([l]); });
            say(() => JSON.stringify([new Proxy([1, [2]], {}), new Proxy([1, 2], { get: (t, k) => k === "length" ? 1 : t[k] })]));
            say(() => JSON.stringify([[1, [2, { a: 3, b: 4 }]], 5], (k, v) => typeof v === "number" ? v + 1 : v));
            say(() => JSON.stringify([[1, { a: [3], b: 4 }]], ["a"]));
            say(() => JSON.stringify(Object.freeze([Object.freeze([1, 2]), Object.freeze({ a: 1 })])));
            say(() => { const o = { a: 1, b: 2 }; Object.defineProperty(o, "b", { enumerable: false }); return JSON.stringify([{ a: 1, b: 2 }, o]); });
            say(() => { const l = [1, 2, 3]; Object.defineProperty(l, 1, { get: () => [7] }); return JSON.stringify([l]); });
            say(() => JSON.stringify([[1n]]));
            say(() => JSON.stringify([[new Number(3), new String("s"), new Boolean(false), new Date(0)]]));
            say(() => { let l = []; for (let i = 0; i < 200; i++) l = [l, i]; return JSON.stringify(l).length; });
            say(() => JSON.stringify([9, 10, 99, 100, 4294967295, 4294967296, 9007199254740991, 9007199254740992, 9007199254740994, -1, -9, -10, 1e20]));
          }
          return out.join("\n");
        })()"#,
        &format!("{ONCE}\n{ONCE}"),
    );
}
