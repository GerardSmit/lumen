const out=[]; const p=(...a)=>out.push(a.map(String).join(' '));
const t=(f)=>{try{return f()}catch(e){return e.name+': '+(e instanceof TypeError)}};
for (const how of [Object.freeze,Object.seal]) {
  class C { #x=1; y=2; set(v){this.#x=v;return this.#x} }
  const mk=[()=>({a:1,b:{c:2}}),()=>({get a(){return 5},set a(v){},b:3}),()=>new C,()=>({}),()=>[1,2],()=>({1:2,z:3,[Symbol.iterator]:4}),()=>Object.create({a:1},{q:{value:1,writable:true}}),()=>Object.assign([],{k:1}),()=>(function(a){return arguments})(1,2), ()=>/x/, ()=>new Map, ()=>Object.defineProperty({},'h',{value:1,enumerable:false,writable:true,configurable:true})];
  for (const m of mk) { const o=how(m()); p(Object.isFrozen(o),Object.isSealed(o),Object.isExtensible(o),JSON.stringify(Object.getOwnPropertyDescriptors(o)));
    p(t(()=>{'use strict';o.a=9;return o.a}),t(()=>{'use strict';delete o.a;return 'a' in o}),t(()=>{'use strict';o.new=1;return o.new}),t(()=>o.set&&o.set(7))); }
}
// a frozen prototype keeps heirs from making the property by assignment
function P(){}; P.prototype.v=1; const set=(o)=>{'use strict';o.v=2;return o.v};
for(let i=0;i<20000;i++)set(new P); p(set(new P)); Object.freeze(P.prototype); p(t(()=>set(new P)));
const w=(o)=>{'use strict';o.a=3;return o.a}; for(let i=0;i<20000;i++)w({a:1}); p(t(()=>w(Object.freeze({a:1}))));
const g=[]; for (let i=0;i<3000;i++) g.push(t(()=>Object.freeze({a:i,b:2}).a)); p(g.length,g[2999]);
// arrays
class A2 extends Array{}; p(A2.of(1,2) instanceof A2, A2.of(1,2).length, Array.of.call(Object,1,2)[1], Array.of.call(undefined,3).length, Array.of().length);
const H=[1,,3,,5]; Array.prototype[1]='P';
p(H.toReversed(),H.with(0,9),H.toSpliced(1,1,'x','y'),H.toSorted(),H.toReversed().hasOwnProperty(1),[...H].copyWithin(0,3),H.slice().copyWithin(0,1).hasOwnProperty(2)); delete Array.prototype[1];
p(Object.keys([1,,3,,5].copyWithin(1,0)),Object.keys([1,2,,4].copyWithin(0,2)),[1,2,3,4,5].copyWithin(1,0,3),Array.prototype.copyWithin.call({length:3,0:'a'},1,0)[1]);
const log=[]; const G={length:3,get 0(){log.push(0);return 0},get 1(){log.push(1);return 1},get 2(){log.push(2);return 2}};
for(const m of ['toReversed','toSorted','with','toSpliced']) Array.prototype[m].call(G,m==='toSorted'?undefined:1,1); p(log);
for (const n of [1,3,10,300,3000]) { const a=Array.from({length:n},(_,i)=>i); const s=[];
 for(let r=0;r<5;r++){ s.push(a.reduceRight((x,y,k,z)=>x*3%1009+y+k+z.length,r),a.reduceRight((x,y)=>x-y),a.findLast((x,k)=>x===r&&k===r),a.findLastIndex(x=>x%7===6),a.findLast(function(x){return this===undefined||x===-1}),a.findLastIndex(()=>false)); } p(s);
 const h=[...a]; delete h[n>>1]; p(h.reduceRight((x,y)=>x+1,0),h.findLast(x=>x===undefined),h.findLastIndex(x=>x===undefined));
 const gr=[...a]; let c=0; p(gr.reduceRight((x,y)=>{ if(c++<5)gr.pop(); return x+y},0),gr.length); }
p(t(()=>[].reduceRight((a,b)=>a)),t(()=>{for(let i=0;i<400;i++)[1,2,3].findLast(x=>{if(i===399)throw new TypeError});}));

p(JSON.stringify(JSON.parse('{"a":[1,2,{"b":3}]}',(k,v)=>typeof v==='number'?v+1:v)));
const pr=new Proxy([],{defineProperty(t,k,d){out.push('def '+k+JSON.stringify(d));return Reflect.defineProperty(t,k,d)}}); function F(){return pr} p(Array.of.call(F,1,2)); 
console.log(out.join('\n'));
