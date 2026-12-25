// identity through nesting, joins, closures, cells, arrays, inner loops, exceptions, labels
const out=[];const N=1500;
class P{constructor(x,y){this.x=x;this.y=y;this.k=null;}add(o){return new P(this.x+o.x,this.y+o.y);}}
function t1(n){const r={x:1,y:n};let a=null,b=null,e=0;for(let i=0;i<n;i++){if(a===b&&a!==null)e++;if(a===r)e+=100;a=r;b=r;}return e;}
function t2(n){const r={x:1,k:null};let w=null,e=0;for(let i=0;i<n;i++){if(w!==null&&w.o===r)e++;w={o:r,v:i};}return e;}
function t3(n){const r={x:1,y:2};let b=null,e=0;for(let i=0;i<n;i++){if(b!==null){b.x+=1;if(r.x!==b.x)e+=1000;}b=(i%3)?r:b;}return e+r.x;}
function t4(n){let p={x:0,y:0};let q=p,e=0;for(let i=0;i<n;i++){if(p===q)e++;p={x:p.x+1,y:q.y};if(i&1)q=p;}return e*1000+p.x+q.x;}
function t5(n){let p={x:0,n:null};let e=0;for(let i=0;i<n;i++){const o=p;p={x:o.x+1,n:null};if(i%7===0)p.n=p;if(p.n===p)e++;if(o===p)e+=1e6;}return e*1000+p.x;}
function t6(n){let a={x:1},b={x:2},e=0;for(let i=0;i<n;i++){[a,b]=[b,a];if(i%5===0)a=b;if(a===b)e++;a.x++;if(i%5===4)b={x:a.x};}return e*1e4+a.x*10+b.x;}
function t7(n){let p={x:0,y:1};let f=()=>p,e=0;for(let i=0;i<n;i++){p={x:p.x+1,y:i};if(f()===p)e++;const q=f();q.x++;if(p.x!==q.x)e+=1e6;}return e*1000+p.x;}
function t8(n){let best=null,s=0;for(let i=0;i<n;i++){const c={x:(i*7)%11,y:i};if(best===null||c.x<best.x){best=c;}if(best===c)s++;best.y++;if(best===c&&c.y!==i+1)s+=1e6;}return s*1000+best.x+best.y;}
function t9(n){let p=new P(0,0),l=[],s=0;for(let i=0;i<n;i++){p=p.add({x:1,y:2});if(i%9===3){l.push(p);p.x+=5;}if(l.length&&l[l.length-1]===p)s++;}for(const o of l)s+=o.x;return s*1000+p.x+p.y;}
function t10(n){let p={x:0,y:0},s=0;for(let i=0;i<n;i++){try{p={x:p.x+1,y:i};if(i%6===2)throw p;s+=p.y;}catch(e){if(e!==p)s+=1e6;e.x+=2;}}return s+p.x*1000;}
function t11(n){let p={x:0,q:{z:0}},s=0;for(let i=0;i<n;i++){const k=p.q;p={x:p.x+1,q:(i&3)?p.q:{z:k.z+1}};if(k===p.q)s++;p.q.z+=2;if((i&3)&&k.z!==p.q.z)s+=1e6;}return s*1000+p.x+p.q.z;}
function t12(n){let h=null,s=0;for(let i=0;i<n;i++){h={v:i,n:h&&h.v%5?h:null};let c=0;for(let q=h;q;q=q.n)c++;s+=c;}return s;}
function t13(n){let a=[1,2],b=a,s=0;for(let i=0;i<n;i++){if(a===b)s++;a=[a[1],a[0]+1];if(i%4===0)b=a;a[0]=(a[0]+b[1])%97;if(a===b&&a[0]!==b[0])s+=1e6;}return s*1000+a[0]+b[1];}
function t14(n){let p={x:-0,y:NaN},s=0;for(let i=0;i<n;i++){s+=Object.is(p.x,-0)?1:0;s+=p.y!==p.y?10:0;p={x:i%3?0:-0,y:i%2?NaN:2147483647+i};}return s+(1/p.x);}
function t15(n){let p={x:1},s=0;for(let i=0;i<n;i++){const o=p;p=i%8===7?null:{x:o?o.x+1:0};if(p===null)s++;else s+=p.x;if(o===p)s+=1e6;}return s;}
function t16(n){let p={x:1,y:2},s=0;outer:for(let i=0;i<n;i++){for(let j=0;j<3;j++){p={x:p.x+j,y:p.y^j};if(p.x%13===0)continue outer;if(p.x>1000){p={x:0,y:p.y};}}const o=p;s+=o.x;if(o!==p)s+=1e6;}return s+p.y;}
function t17(n){let p={x:1,y:2},m=new Map,s=0;for(let i=0;i<n;i++){p={x:p.x+1,y:i};if(i%16===5)m.set(p,i);if(m.has(p))s++;}return s*1000+m.size;}
function t18(n){let p={get g(){return this.x*2},x:1},s=0;for(let i=0;i<n;i++){s+=p.g;p.x=i&7;}return s;}
function* g19(n){let p={x:0,y:0};for(let i=0;i<n;i++){const o=p;p={x:p.x+1,y:i};if(i%10===0){const r=yield p;if(r!==p)p.x+=1e6;p.x++;}if(o===p)p.x+=1e6;}return p.x;}
function t19(n){let s=0;const it=g19(n);let r=it.next();while(!r.done){r.value.y=1;s+=r.value.x;r=it.next(r.value);}return s+r.value;}
function t20(n){let a={x:1,k:null},b={x:2,k:null},s=0;for(let i=0;i<n;i++){a.k=b;b=a;a={x:i&3,k:null};if(b.k===a)s+=1e6;if(b.k&&b.k.k)b.k.k=null;s+=b.k?b.k.x:0;}return s;}
const T=[t1,t2,t3,t4,t5,t6,t7,t8,t9,t10,t11,t12,t13,t14,t15,t16,t17,t18,t19,t20];
for(const [k,t] of T.entries()){let s=[];for(let r=0;r<600;r++){const v=t(10+r%23);if(r%150===0)s.push(v);}s.push(t(N));out.push((k+1)+' '+s.join());}
out.join('\n');
