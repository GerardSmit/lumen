//! What a function reads after something in it threw.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn a_handler_sees_the_values_from_before_the_throw() {
    check(
        "function thrown(b) {
           if (!Array.isArray(b)) b = [];
           try { throw null; } catch (e) { }
           missing *= b.length;
         }
         function bad(s) { if (s & 1) throw new Error('odd'); return [s]; }
         function kept(s) {
           let x = [s, 1];
           try { x = bad(s); } catch (e) { x.push(2); }
           return x.length;
         }
         function parsed(t) {
           let x = { n: t.length };
           try { x = JSON.parse(t); } catch (e) { x.n++; }
           return x.n;
         }
         function read(o) {
           let x = { n: 7 };
           try { x = o.p.q; } catch (e) { return x.n + 1; }
           return x;
         }
         function inner(k) {
           let a = [k], b = [k, k];
           try { try { a = bad(k); throw a; } catch (e) { b = a.concat(b); if (k % 3 === 0) throw b; } finally { a.push(b.length); } } catch (e) { return e.length * 10 + a.length; }
           return a.length * 100 + b.length;
         }
         function use(f, v) { return f(v); }
         const seen = {};
         function note(k, x) { (seen[k] ||= new Set()).add(x); }
         for (let i = 0; i < 4000; i++) {
           try { use(thrown); } catch (e) { note('thrown', e.name); }
           note('kept', use(kept, i % 4)); note('parsed', use(parsed, i % 3 ? JSON.stringify({ n: i % 5 }) : '{x' + i % 7));
           note('read', use(read, i % 5 ? { p: { q: i % 5 } } : {})); note('inner', use(inner, i % 12));
         }
         Object.entries(seen).map(([k, v]) => k + ':' + [...v]).join(' ')",
        "thrown:ReferenceError kept:1,3 parsed:4,1,2,0,3 read:8,1,2,3,4 inner:32,203",
    );
}
