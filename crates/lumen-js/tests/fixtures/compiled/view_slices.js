const out=[]; const p=(...a)=>out.push(a.map(x=>typeof x==='symbol'?'sym':String(x)).join(' '));
const t=(f)=>{try{return f()}catch(e){return e.name}};
const sl=(u,a,b)=>u.slice(a,b);
for (const K of [Uint8Array,Int8Array,Uint8ClampedArray,Int16Array,Uint16Array,Int32Array,Uint32Array,Float32Array,Float64Array,BigInt64Array,BigUint64Array]) {
  const big=K===BigInt64Array||K===BigUint64Array; const u=K.from({length:9},(_,i)=>big?BigInt(i*3):i*3);
  for(let r=0;r<300;r++) for (const [a,b] of [[],[2],[2,5],[-3],[-3,-1],[5,2],[0,99],[1.7,4.2],[undefined,3]]) { const v=sl(u,a,b); if(r===299) p(K.name,a,b,v,v.length,v.buffer!==u.buffer,v.byteOffset,v.buffer.byteLength,v instanceof K,Object.prototype.toString.call(v)); }
  const w=new K(u.buffer,K.BYTES_PER_ELEMENT*2,4); p(sl(w,1),sl(w,1).buffer.byteLength, w.map(x=>x).join(), w.filter((x,i)=>i%2).join()); const c=sl(u,0,3); c[0]=big?7n:7; p(u[0],c[0]);
}
class Sub extends Uint8Array {} const sb=new Sub([1,2,3]); for(let i=0;i<300;i++)sl(sb,1); p(sl(sb,1) instanceof Sub, sb.map(x=>x*2) instanceof Sub, sb.filter(x=>x>1).constructor===Sub);
const own=new Uint8Array([1,2,3]); own.constructor=Uint16Array; p(sl(own,1).constructor.name); own.constructor=5; p(t(()=>sl(own,1)));
const rb=new ArrayBuffer(4,{maxByteLength:8}); const tr=new Uint8Array(rb); p(sl(tr,1)); rb.resize(8); p(sl(tr,1)); const fx=new Uint8Array(rb,2,4); rb.resize(3); p(t(()=>sl(fx,0)));
const db=new Uint8Array(4); db.buffer.transfer(); p(t(()=>sl(db,0)), t(()=>sl({},0)), t(()=>sl(new Uint8Array(3),{valueOf(){throw new RangeError}})));
p(sl(new Uint8Array(new SharedArrayBuffer(4)),1).buffer.constructor.name);
const fe=(x)=>Object.fromEntries(x); const S1=Symbol('q');
for(let i=0;i<300;i++) fe([['a',i]]);
p(JSON.stringify(fe([['a',1],['b',2],['a',3],[5,'x'],[1,'y'],[null,1],[undefined,2],[true,3],[1.5,4]])),fe([[S1,4]])[S1],JSON.stringify(fe(new Map([['m',1],[{toString(){return 'ob'}},2]]))),t(()=>fe([1])),t(()=>fe(['ab'])),t(()=>fe(5)),t(()=>fe(null)),JSON.stringify(fe([{0:'k',1:'v'},['only']])),JSON.stringify(fe([])),JSON.stringify(fe(new Set([['s',1]]))),JSON.stringify(fe([,].concat([['z',1]]).slice(1))),t(()=>fe([,])),t(()=>fe([['a',1],[{toString(){throw new RangeError}},2]])));
const pr=fe([['__proto__',1]]); p(Object.getPrototypeOf(pr)===Object.prototype,Object.keys(pr)); const src=[['a',1],[{toString(){src.push(['late',9]);return 'b'}},2]]; p(JSON.stringify(fe(src)));
let closed=0; p(t(()=>fe({[Symbol.iterator](){return {next(){return {value:1,done:false}},return(){closed++;return {}}}}})),closed); p(JSON.stringify(fe((function*(){yield ['g',1]})())));
// A view that has the prototype of another kind makes views of that kind.
for (const K of [Float64Array, BigInt64Array]) {
  for (let i = 0; i < 300; i++) { sl(new K(1)); new K(1).subarray(0); }
  const u = new Uint8Array(8); Object.setPrototypeOf(u, K.prototype);
  p(t(() => sl(u).byteLength), t(() => u.map((x) => x + 1000)), t(() => u.subarray(0).length), t(() => u.filter(() => true).byteLength));
}
Object.defineProperty(Object.getPrototypeOf(Uint8Array),Symbol.species,{value:Uint16Array}); p(sl(new Uint8Array([1,2,3]),1).constructor.name,new Uint8Array([1,2]).map(x=>x).constructor.name);
Array.prototype[Symbol.iterator]=function*(){yield ['patched',1]}; p(JSON.stringify(fe([['a',1]])));
console.log(out.join('\n'));
