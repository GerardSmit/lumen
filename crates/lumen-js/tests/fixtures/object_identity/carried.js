function f(n){ const r={x:1,y:n}; let best=null,e=0; for(let i=0;i<n;i++){ if(best===r) e++; best=r; } return e+r.y; }
function g(n){ const r={x:1,y:n}; let best=null,e=0; for(let i=0;i<n;i++){ r.x+=i; if(best!==null) e+=best.x; best=(i&1)?r:best; } return e+r.y; }
function h(n){ const r={x:1,y:n}; let q=null,e=0; for(let i=0;i<n;i++){ for(let z=0;z<9;z++){ if(q===r)e++; if(z===7)q=r; if(z===8)q=null; } } return e+r.y; }
let s=[0,0,0]; for(let k=0;k<3000;k++){ s[0]+=f(20+k%3); s[1]=(s[1]+g(20+k%3))%1000003; s[2]+=h(10); } s.join();
