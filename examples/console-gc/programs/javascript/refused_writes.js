const out = [], log = (s) => out.push(String(s));
class P { constructor(x) { this.x = x; } set both(v) { this.x = v; } put(v) { this.x = v; } }
const p = Object.freeze(new P(1));
try { p.both = 5; log("A ignored " + p.x); } catch (e) { log("A " + e.name); }
try { p.put(5); log("B ignored " + p.x); } catch (e) { log("B " + e.name); }
const sets = (q, n) => { for (let i = 0; i < n; i++) q.both = i; return q.x; };
try { log("C ignored " + sets(p, 3)); } catch (e) { log("C " + e.name); }
const puts = (q, n) => { for (let i = 0; i < n; i++) q.put(i); return q.x; };
try { log("D ignored " + puts(p, 3)); } catch (e) { log("D " + e.name); }
function strictly(o) { "use strict"; o.x = 9; } try { strictly(p); log("E ignored"); } catch (e) { log("E " + e.name); }
const own = Object.defineProperty({ x: 1 }, 'both', { get() { return 3; } });
try { own.both = 5; log("ignored " + own.both); } catch (e) { log(e.name); }
const frozen = Object.freeze({ a: 1 }); try { frozen.a = 2; log("ignored " + frozen.a); } catch (e) { log(e.name); }
try { log(sets(own, 3)); } catch (e) { log(e.name); }
console.log(out.join('\n'));
