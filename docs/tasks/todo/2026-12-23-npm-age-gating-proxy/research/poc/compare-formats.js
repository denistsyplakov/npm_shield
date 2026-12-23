const fs=require('fs');
for(const n of ['next','typescript','_types_2fnode','esbuild','react','npm']){
 let t=Date.now();const f=JSON.parse(fs.readFileSync(n+'.full.json'));const ms=Date.now()-t;const a=JSON.parse(fs.readFileSync(n+'.abb.json'));
 const vk=new Set(),top=Object.keys(a);let miss={},inst=0,bad=0,diff={};
 for(const [v,m] of Object.entries(a.versions)){for(const k of Object.keys(m)){vk.add(k);const fv=f.versions[v];if(!fv||!(k in fv))miss[k]=(miss[k]||0)+1;else if(JSON.stringify(fv[k])!==JSON.stringify(m[k]))diff[k]=(diff[k]||0)+1}
  const s=f.versions[v]?.scripts||{};const d=!!(s.preinstall||s.install||s.postinstall);if(d)inst++;if(d!==!!m.hasInstallScript)bad++}
 console.log(n,'parse',ms,'versions',Object.keys(f.versions).length,'time',Object.keys(f.time).length,'noTime',Object.keys(f.versions).filter(v=>!f.time[v]).length,'timeNoVersion',Object.keys(f.time).filter(v=>!f.versions[v]).length,'\n top',top.join(),'| fulltop',Object.keys(f).join(),'\n keys',[...vk].join(),'\n missingInFull',miss,'diff',diff,'installScripts',inst,'mismatch',bad)
}
