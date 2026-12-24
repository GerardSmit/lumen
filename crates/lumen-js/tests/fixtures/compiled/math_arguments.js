let c=0; const t=(n,f)=>{ try { console.log(n + " " + f()); } catch (e) { console.log(n + " threw " + e); } };
const bad={valueOf(){ throw 'err'; }}, cnt={valueOf(){ c++; return 1; }};
t('a',()=>Math.hypot(Infinity,-Infinity,NaN,0,-0,bad,cnt)); t('b',()=>Math.hypot(bad)); t('c',()=>Math.hypot(1,bad)); t('d',()=>Math.hypot(1,2,bad)); t('e',()=>Math.hypot(Infinity,bad)); t('f',()=>Math.max(NaN,bad,cnt)); t('g',()=>Math.min(1,2,3,bad)); t('h',()=>Math.hypot(1,2,3,cnt)); t('i',()=>Math.hypot(1,2,3,cnt,cnt));
t('j',()=>Math.hypot(3,4,cnt)); t('k',()=>Math.pow(bad,1)); t('l',()=>Math.hypot(1,2,3,4,5,6,7,cnt)); console.log(String(c));
const few = [() => Math.hypot(), () => Math.hypot(-3), () => Math.atan2(1), () => Math.pow(2), () => Math.imul(3), () => Math.max(), () => Math.min(5), () => Math.abs(-1, bad), () => Math.sqrt(4, 9)];
for (const f of few) { let v; for (let i = 0; i < 300; i++) v = f(); console.log(String(v)); }
let sum = 0; for (let i = 0; i < 3000; i++) sum += Math.hypot(i, 1, 2) + Math.hypot(i, i) + Math.max(i, 3, i + 1); console.log(String(sum));
