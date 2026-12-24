const out=[]; const show=v=>out.push(String(v));
function tests(re,s){ let k=0; if (re.exec(s)) k+=1; re.exec(s); if (!s.match(re)) k+=2; s.match(re); const m=re.exec(s); return k+':'+re.lastIndex+':'+(m?m.index+m[0]:'-')+':'+RegExp.lastMatch; }
function loop(re,s){ let n=0; while(re.exec(s)) n++; return n+':'+re.lastIndex; }
function cut(a,i,n){ a.splice(i,n); if (a.splice(0,1)) a.push(9); const r=a.splice(1); return a.join()+'|'+r.join(); }
function odd(re,s){ let k=0; try { re.exec(s); if (re.exec(s)) k=1; } catch(e) { k=e.message; } return k; }
class Noted extends Array { static get [Symbol.species]() { made++; return Array; } } let made=0;
const R=[/a(b)?/,/a(b)?/g,/b/y,/zz/,/^/g,/(?<x>\d+)/g], T=['','ab','cabab','xx12 34','b','ébab'];
let r=0;
for (let k=0;k<3000;k++) { const last=k>2990;
  for (const re of R) for (const s of T) { re.lastIndex=k%3; const a=tests(re,s), b=(re.global)?(re.source==='^'?'':loop(re,s)):''; if(last) show(a+' '+b); }
  const c=cut([1,2,3,4,5,6,'a',{}],k%4-1,k%3), d=cut([],0,1), e=cut([1,,3],0,1); if(last) show(c+d+e);
  const f=new Noted(1,2,3); f.splice(0,1); if(last) show(f.length+' '+(made===k+1));
  if(k===2995){ const o=/q/; o.exec=()=>{throw new Error('own')}; show(odd(o,'q')); }
  if(k===2996) show(odd(/q/,{toString(){throw new Error('text')}}));
  if(k===2997) show(odd({exec:()=>[]},'q')); }
show(cut(Object.freeze([]).slice(),0,0));
try { cut(Object.freeze([1,2,3]),0,1) } catch(e) { show(e.constructor.name) }
console.log(out.join('\n'));
