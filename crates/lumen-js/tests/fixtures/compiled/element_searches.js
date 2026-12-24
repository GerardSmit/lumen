const out=[];const o={},s=Symbol();
const A=[[],[1,2,3],[0,-0,NaN,1.5],['a','bb','a','ccc'],[1,,3],[undefined,null,true,false],[o,s,10n,'10',10],Array.from({length:40},(_,i)=>i),Array.from({length:40},(_,i)=>'k'+i),[...Array.from({length:17},(_,i)=>i*2),,5]];
const V=[1,0,-0,NaN,1.5,'a','bb',undefined,null,true,false,o,s,10n,'10',10,16,17,39,40,'k39','k'+8,5,'zz'];
for(let r=0;r<400;r++)for(const a of A)for(const v of V){const x=[a.indexOf(v),a.includes(v),a.lastIndexOf(v)];if(r===399)out.push(x.join());}
console.log(out.join(' '));
