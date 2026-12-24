const out=[];const log=(...a)=>out.push(a.map(String).join(' '));
class It { constructor(n){this.n=n;} [Symbol.iterator](){ let i=0; const n=this.n; return { next(){ return i<n?{value:i++,done:false}:{value:undefined,done:true}; } }; } }
function sum(it){ let k=0; for(const v of it) k+=v; return k; }
function rounds(f,n){ let r; for(let i=0;i<n;i++) r=f(i); return r; }
log(rounds(()=>sum(new It(9)),3000));
// closed on break, not after an error in next
function closing(kind){ const ev=[]; const it={ i:0, [Symbol.iterator](){ ev.push('iter'); return this; }, next(){ if(kind==='throw'&&this.i===2) throw new Error('n'); return {get done(){ if(kind==='done'&&this.v===2) throw new Error('d'); return false; }, v:this.i, get value(){ if(kind==='value'&&this.v===2) throw new Error('v'); return this.v; }, i:this.i++}; }, return(){ ev.push('ret'); return {}; } };
 try { for(const v of it){ ev.push(v); if(v===3){ if(kind==='break') break; if(kind==='body') throw new Error('b'); if(kind==='ret') return ev.join(); } if(v>5) break; } } catch(e){ ev.push(e.message); } return ev.join(); }
for(const k of ['throw','done','value','break','body','ret','none']) log(k, rounds(()=>closing(k),800));
// destructuring
function des(kind){ const ev=[]; const it={ i:0, [Symbol.iterator](){ return this; }, next(){ ev.push('n'+this.i); if(kind==='throw'&&this.i===1) throw new Error('x'); return {done:kind==='short'&&this.i>=1, value:this.i++}; }, return(){ ev.push('r'); return {}; } };
 try { let a,b,c; [a,,b=7,...c]=kind==='rest'?[1,2,3,4,5]:kind==='short'?it:[0]; ev.push(a,b,c.length); if(kind!=='rest'){ const [x=1,y=2]=it; ev.push(x,y);} } catch(e){ ev.push(e.message); } return ev.join(); }
for(const k of ['throw','short','rest','none']) log(k, rounds(()=>des(k),800));
// bad iterators
const bad=[()=>{for(const x of 5);},()=>{for(const x of {});},()=>{for(const x of undefined);},()=>{for(const x of null);},()=>{for(const x of {[Symbol.iterator]:1});},()=>{for(const x of {[Symbol.iterator](){return 1}});},()=>{for(const x of {[Symbol.iterator](){return {}}});},()=>{for(const x of {[Symbol.iterator](){return {next:5}}});},()=>{for(const x of {[Symbol.iterator](){return {next(){return 1}}}});},()=>{for(const x of {[Symbol.iterator](){return {next:null}}});},()=>{for(const x of {[Symbol.iterator](){return {next:{}}}});},()=>{const [a]={[Symbol.iterator](){return {next:-1,return(){log('ret');return {}}}}};}];
for(const f of bad){ let r; for(let i=0;i<60;i++) try{ f(); r='ok'; }catch(e){ r=e.constructor.name; } log(r); }
while(out[out.length-2]==='ret') out.splice(out.length-2,1);
// strings
function chars(s){ const r=[]; for(const c of s) r.push(c.length,c); return r.join('|'); }
log(rounds(()=>chars('aé😀z'),1500)); log(rounds(()=>chars(''),1500)); log(chars('\ud83d'+'\ude00'+'x'));
function first(s){ for(const c of s) return c; } log(rounds(()=>first('hello'),2000));
{ const [a,b,...c]='x😀yz'; log(a,b,c.join()); } log([...'ab😀'].length, Array.from('ab😀').length, Math.max(...'123'));
// generators
function* g(n){ try { for(let i=0;i<n;i++) yield i; return 99; } finally { log.f=(log.f||0)+1; } }
log(rounds(()=>sum(g(7)),2000), log.f);
function stop(n){ for(const v of g(100)) if(v===n) return v; } log(rounds(()=>stop(4),2000), log.f);
function* dele(){ yield* g(3); yield* [7,8]; yield* {[Symbol.iterator](){ let i=0; return {next(){ return {value:i,done:i++>1}; }}}}; } log(rounds(()=>sum(dele()),1000));
function* thr(){ yield 1; throw new Error('gen'); } log(rounds(()=>{ try { return sum(thr()); } catch(e){ return e.message; } },1000));
// entries, keys, values
const arr=[3,1,2];
function ent(){ let k=''; for(const [i,v] of arr.entries()) k+=i+':'+v+';'; for(const i of arr.keys()) k+=i; for(const v of arr.values()) k+=v; for(const v of arr[Symbol.iterator]()) k+=v; return k; } log(rounds(ent,1500));
class Bag { constructor(){ this.a=[1,2,3]; } [Symbol.iterator](){ return this.a.values(); } *pairs(){ for(const x of this.a) yield [x,x*2]; } }
const bag=new Bag(); log(rounds(()=>sum(bag),2000)); log(rounds(()=>{ let k=0; for(const [a,b] of bag.pairs()) k+=a*b; return k; },1500));
class Sub extends Array { *[Symbol.iterator](){ yield 5; yield 6; } } log(rounds(()=>sum(Sub.of(1,2,3)),1000));
const m=new Map([[1,2],[3,4]]); function maps(){ let k=0; for(const [a,b] of m) k+=a*b; for(const x of m.values()) k+=x; for(const [a,b] of m.entries()) k+=b; return k; } log(rounds(maps,1500));
// mixed kinds at one place
const all=[[1,2],new It(3),new Set([4]),g(3),'12',new Bag()]; function mix(x){ let k=0; for(const v of x) k+=+v; return k; } for(let i=0;i<600;i++) for(const x of all) mix(x); log(all.map(mix));
// next is read once, and may change
{ let n=0; const it={ [Symbol.iterator](){ return { get next(){ n++; return ()=>({done:this.c++>3,value:1}); }, c:0 }; } }; log(sum({[Symbol.iterator](){ let c=0; const o={get next(){ n++; return ()=>{ o.x=1; return {done:c++>3,value:c}; }; }}; return o; }}), n); }
// nested and labelled
function lab(){ let k=0; outer: for(const a of new It(5)){ for(const b of new It(5)){ if(b===3) continue outer; if(a===3) break outer; k+=a*b; } } return k; } log(rounds(lab,800));
// string iterator replaced
{ const old=String.prototype[Symbol.iterator]; String.prototype[Symbol.iterator]=function*(){ yield 'r'; }; log(chars('abc')); String.prototype[Symbol.iterator]=old; log(chars('abc')); }
{ const P=Object.getPrototypeOf(''[Symbol.iterator]()); const old=P.next; P.next=function(){ const r=old.call(this); if(!r.done) r.value='<'+r.value+'>'; return r; }; log(chars('ab')); P.next=old; P.return=function(){ log('closed',typeof this); return {}; }; first('ab'); delete P.return; first('ab'); }
{ const P=Object.getPrototypeOf([][Symbol.iterator]()); const old=P.next; const it=[1,2,3]; P.next=function(){ const r=old.call(this); if(!r.done) r.value*=10; return r; }; log(sum(it)); P.next=old; log(sum(it)); }
console.log(out.join('\n'));
{ const out2=[]; const say=(...a)=>out2.push(a.join(' '));
function cat(s,at){ let r=''; for(const c of s){ if(c===at) break; r=c+r; } return r; }
let flat='abc'; for(let i=0;i<200;i++) flat+=String.fromCharCode(97+i%26);
say(rounds(i=>cat(flat+i,'!'),1500)); say(rounds(i=>cat('käse '+i,'!'),1500)); say(rounds(i=>cat('stop!here','!'),1500));
function two(s){ let k=0; for(const a of s) for(const b of s) if(a===b) k++; return k; } say(rounds(()=>two('hello world'),500), two('zß😀ß'));
function ent2(a){ let k=0; for(const [i,v] of a.entries()){ k+=i*v; if(i===5) break; } return k; } say(rounds(()=>ent2([1,2,3]),900), rounds(()=>ent2([1,2,3,4,5,6,7,8]),900), ent2([1,,3]));
function grow(){ const a=[1,2]; let k=0; for(const [i,v] of a.entries()){ if(a.length<6) a.push(v+i); k+=v; } return k+':'+a; } say(rounds(grow,900));
function keep(a){ const all=[]; for(const e of a.entries()) all.push(e); return JSON.stringify(all); } say(rounds(()=>keep(['x','y']),900));
function keys(a){ let r=''; for(const i of a.keys()) r+=i; return r; } say(rounds(()=>keys([5,,7]),900));
const AP=Object.getPrototypeOf([][Symbol.iterator]()); AP.return=function(){ say('ret', this.next().value+''); return {}; }; ent2([1,1,1,1,1,1,9,9]); delete AP.return; say(ent2([1,1,1,1,1,1,9,9]));
class NL { constructor(){ this.nodes=[1,2,3]; } entries(){ return this.nodes.entries(); } } const nl=new NL(); say(rounds(()=>{ let k=0; for(const [i,n] of nl.entries()) k+=i*n; return k; },900));
const bs=[]; for(let i=0;i<4;i++) bs.push(((a,b)=>a*10+b).bind(null,i)); say(rounds(()=>{ let k=0; for(const b of bs) k+=b(3); return k; },900)); bs.push((()=>7).bind(null,1,2)); say(rounds(()=>{ let k=0; for(const b of bs) k+=b(3); return k; },900));
console.log(out2.join('\n')); }
