const out=[]; const show=(...a)=>out.push(a.map(String).join(' '));
function sum(o){ let k=''; for(const p in o) k+=p+'='+o[p]+';'; return k; }
function gone(o){ let k=''; for(const p in o){ k+=p; delete o.b; } return k; }
function added(o){ let k=''; for(const p in o){ k+=p; o['n'+p]=1; if(k.length>50) break; } return k; }
function nested(o){ let k=0; for(const p in o) for(const q in o) if(p<q) k++; return k; }
class A { constructor(){ this.x=1; this.y=2; } m(){} get g(){return 1} }
class B extends A { constructor(){ super(); this.z=3; } }
function F(){ this.own=1; } F.prototype.shared=2;
const vals=[{a:1,b:2,c:3},{},null,undefined,0,'xyz',[4,5,6],[1,,3],new A,new B,new F,Object.create({up:1}),Object.create(null),{2:'two',1:'one',z:0},function f(){},new Map([[1,2]]),new Uint8Array(3),Object.freeze({q:1}),Symbol('s'),7n,true];
Object.defineProperty(vals[0],'hidden',{value:1,enumerable:false});
function all(r){ let s=''; for(const v of vals) s+=(typeof v==='symbol'?'':sum(v))+'|'; return s; }
for(let r=0;r<800;r++){ const s=all(r)+gone({a:1,b:2,c:3})+added({a:1,b:2})+nested(vals[0]); if(r%200===199) show(s);
 if(r===250) Object.prototype.late='L'; if(r===260) { show(all()); Object.defineProperty(Object.prototype,'late',{enumerable:false}); show(all()); }
 if(r===270) { Object.defineProperty(Object.prototype,'late',{enumerable:true}); show(all()); delete Object.prototype.late; show(all()); }
 if(r===450) A.prototype.extra='E'; if(r===460) { show(all()); delete A.prototype.extra; }
 if(r===650) { Object.setPrototypeOf(vals[1],{viaProto:1}); show(all()); } }
const px=new Proxy({a:1,b:2},{ownKeys(){return ['b','a']},getOwnPropertyDescriptor(){return {value:1,enumerable:true,configurable:true}}}); show(sum(px));
console.log(out.join('\n'));
