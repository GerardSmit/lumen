//! Values that lose the place that kept them, while compiled code still reads them.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

/// `count` objects move from the fields of one object to those of another and are read behind that.
fn moved(count: usize, inner: &str) -> String {
    let each = |f: &dyn Fn(usize) -> String, by: &str| (0..count).map(f).collect::<Vec<_>>().join(by);
    let read = each(&|k| format!("v{k} = from.f{k}"), ", ");
    let store = each(&|k| format!("from.f{k} = {{ n: v{k}.n + 1, up: to.f{k} }}; to.f{k} = null;"), "\n");
    let sum = each(&|k| format!("v{k}.n * {}", k + 1), " + ");
    let fields = each(&|k| format!("f{k}: {{ n: {k}, up: null }}"), ", ");
    format!(
        "function move(from, to) {{ const {read}; {store} return {sum}; }}
         {inner}
         function make() {{ return {{ {fields} }}; }}
         const a = make(), b = make();
         let all = 0;
         for (let r = 0; r < 60; r++) all = (all * 7 + many(a, b, 100)) % 1000003;
         [all, a.f0.n, a.f{}.n, b.f0].join()",
        count - 1
    )
}

#[test]
fn many_replaced_in_one_go_are_read_behind_it() {
    let alone = "function many(a, b, n) { let s = 0; for (let i = 0; i < n; i++) s += move(a, b); return s; }";
    let nested = "function step(a, b, i) { if (i < 0) return 0; const s = move(a, b); return s + a.f0.n; }
                  function many(a, b, n) { let s = 0; for (let i = 0; i < n; i++) s += step(a, b, i); return s; }";
    for count in [3, 7, 9, 12, 20] {
        for inner in [alone, nested] {
            let (mut n, mut all) = (vec![0u64; count], 0u64);
            n.iter_mut().enumerate().for_each(|(k, n)| *n = k as u64);
            for _ in 0..60 {
                let mut s = 0;
                for _ in 0..100 {
                    s += n.iter().enumerate().map(|(k, n)| n * (k as u64 + 1)).sum::<u64>();
                    n.iter_mut().for_each(|n| *n += 1);
                    s += if inner == nested { n[0] } else { 0 };
                }
                all = (all * 7 + s) % 1000003;
            }
            check(&moved(count, inner), &format!("{all},{},{},", n[0], n[count - 1]));
        }
    }
}

#[test]
fn a_tree_whose_nodes_trade_places_stays_in_order() {
    check(
        "function Node(key) { this.key = key; this.left = null; this.right = null; }
         function splay(root, key) {
             const dummy = new Node(0);
             let left = dummy, right = dummy, t = root;
             for (;;) {
                 if (key < t.key) {
                     if (!t.left) break;
                     if (key < t.left.key) {
                         const y = t.left; t.left = y.right; y.right = t; t = y;
                         if (!t.left) break;
                     }
                     right.left = t; right = t; t = t.left;
                 } else if (key > t.key) {
                     if (!t.right) break;
                     if (key > t.right.key) {
                         const y = t.right; t.right = y.left; y.left = t; t = y;
                         if (!t.right) break;
                     }
                     left.right = t; left = t; t = t.right;
                 } else break;
             }
             left.right = t.left; right.left = t.right; t.left = dummy.right; t.right = dummy.left;
             return t;
         }
         function insert(root, key) {
             const node = new Node(key);
             if (!root) return node;
             root = splay(root, key);
             if (key < root.key) { node.right = root; node.left = root.left; root.left = null; }
             else { node.left = root; node.right = root.right; root.right = null; }
             return node;
         }
         function remove(root, key) {
             root = splay(root, key);
             if (!root.left) return root.right;
             const right = root.right;
             root = splay(root.left, key);
             root.right = right;
             return root;
         }
         function walk(t, to) { if (t) { walk(t.left, to); to.push(t.key); walk(t.right, to); } return to; }
         let root = null, seed = 1;
         const next = () => seed = seed * 48271 % 2147483647;
         const keys = [];
         for (let i = 0; i < 300; i++) { const k = next(); keys.push(k); root = insert(root, k); }
         for (let i = 0; i < 9000; i++) {
             root = remove(root, keys[i % 300]);
             root = insert(root, keys[i % 300] = next());
         }
         const all = walk(root, []);
         [all.length, all.every((k, i) => i === 0 || all[i - 1] < k), all.join() === [...keys].sort((a, b) => a - b).join()].join()",
        "300,true,true",
    );
}
