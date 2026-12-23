// wait for ban lift (max ~50s), then bulk probe + paced probe 1.5 rps for 25s
const fs=require('fs');const s=new Set();for(const f of ['next','npm','react']){const d=JSON.parse(fs.readFileSync(`reg/${f}.full.json`));for(const m of Object.values(d.versions))for(const n of Object.keys(m.devDependencies||{}))if(!n.startsWith('@'))s.add(n)}
const names=[...s],u='https://api.npmjs.org/downloads/point/last-week/',z=ms=>new Promise(r=>setTimeout(r,ms)),T=Date.now(),el=()=>((Date.now()-T)/1000).toFixed(1);
(async()=>{let ok=false;for(let i=0;i<4&&!ok;i++){const r=await fetch(u+'lodash');console.log(el(),'lodash',r.status);ok=r.ok;if(!ok)await z(15000)}
if(!ok)return;
let r=await fetch(u+names.slice(0,128).join(','));let j=await r.json().catch(()=>null);console.log(el(),'bulk128',r.status,j&&Object.keys(j).length,'nulls',j&&Object.values(j).filter(x=>!x).length);
r=await fetch(u+'lodash,nonexist-zzz-qqq-1');console.log('bulk missing',r.status,await r.text());
r=await fetch(u+'lodash,@types/node');console.log('bulk scoped',r.status,(await r.text()).slice(0,150));
const c={};let first=-1;const ps=[];for(let k=0;k<38;k++){ps.push(fetch(u+names[200+k]).then(r=>{c[r.status]=(c[r.status]||0)+1;if(r.status==429&&first<0)first=k}));await z(660)}await Promise.all(ps);console.log(el(),'paced 1.5rps',c,'first429',first)})()
