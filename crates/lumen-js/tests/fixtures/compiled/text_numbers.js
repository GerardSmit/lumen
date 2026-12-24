const out=[]; const log=(...a)=>out.push(a.map(v=>Object.is(v,-0)?'-0':String(v)).join(' '));
const T=['','a','hello world hello','aaaaaaaaab','x'.repeat(300)+'needle','é1','0x1f','12px','  42 ','-7','+8','12.9','007','1e3','999999999999999','12345678901234567890','-','.5','Infinity','0b11','١٢'];
const N=['','a','o','hello','aab','needle','x','é','zz','ld h','lo'];
for (let r=0;r<30;r++) for (const t of T) { if (r===29) { for (const n of N) log(t.length>40?'long':t,n,t.indexOf(n),t.indexOf(n,3),t.includes(n),t.includes(n,2),t.startsWith(n),t.endsWith(n),t.lastIndexOf(n)); log(parseInt(t),parseInt(t,10),parseInt(t,16),parseInt(t,2),parseInt(t,37),Number(t),t.slice(2,-1),t.toUpperCase().slice(-9),t.at(-1),t.charAt(1)); } else for (const n of N) { t.indexOf(n); t.includes(n); parseInt(t); t.slice(1); t.toLowerCase(); } }
for (const n of [0,-0,0.5,-0.5,1e-7,-1e-7,1e-6,1e21,1e20,-123.9,NaN,Infinity,2**31,9007199254740993]) { let v; for (let i=0;i<200;i++) v=parseInt(n); log(v,parseInt(n,10),parseInt(n,8)); }
console.log(out.join('\n'));
