// PoC: MODE=rewrite|keep. Rule: hidden versions set via POST /ctl {pkg:[versions]}; logs requests.
const http=require('http'),crypto=require('crypto');const MODE=process.env.MODE,PORT=+process.env.PORT;let hidden={};let log=[];
http.createServer(async(q,r)=>{const chunks=[];for await(const c of q)chunks.push(c);const body=Buffer.concat(chunks);
 if(q.url==='/ctl'){hidden=JSON.parse(body);log=[];return r.end('ok')} if(q.url==='/log'){return r.end(log.join('\n')+'\n')}
 let st=0;const done=(s,h,b)=>{log.push(`${s} ${q.method} ${q.url} inm=${!!q.headers['if-none-match']} accept=${(q.headers.accept||'').slice(0,40)} enc=${q.headers['content-encoding']||''}`);r.writeHead(s,h);r.end(b)};
 const p=decodeURIComponent(q.url);
 if(p.startsWith('/-/npm/v1/security/')){const h={'content-type':q.headers['content-type']||'application/json'};if(q.headers['content-encoding'])h['content-encoding']=q.headers['content-encoding'];const u=await fetch('https://registry.npmjs.org'+q.url,{method:q.method,headers:h,body});return done(u.status,{'content-type':'application/json'},Buffer.from(await u.arrayBuffer()))}
 const t=p.match(/^\/((?:@[^/]+\/)?[^/]+)\/-\/(.+)\.tgz$/);
 if(t){const v=t[2].slice(t[1].split('/').pop().length+1);if((hidden[t[1]]||[]).includes(v))return done(403,{'content-type':'application/json'},JSON.stringify({error:`${t[1]}@${v} hidden by npm_shield`}));const u=await fetch('https://registry.npmjs.org'+p);return done(u.status,{'content-type':'application/octet-stream'},Buffer.from(await u.arrayBuffer()))}
 const name=p.slice(1);const u=await fetch('https://registry.npmjs.org/'+name.replace('/','%2f'));if(!u.ok)return done(404,{'content-type':'application/json'},'{"error":"Not found"}');
 const d=await u.json();for(const v of hidden[name]||[]){delete d.versions[v];delete d.time[v];for(const k in d['dist-tags'])if(d['dist-tags'][k]===v)delete d['dist-tags'][k]}
 if(!Object.keys(d.versions).length)return done(404,{'content-type':'application/json'},'{"error":"Not found"}');
 if(!d['dist-tags'].latest)d['dist-tags'].latest=Object.keys(d.versions).filter(v=>!v.includes('-')).pop();
 if(MODE==='rewrite')for(const v in d.versions)d.versions[v].dist.tarball=d.versions[v].dist.tarball.replace('https://registry.npmjs.org',`http://${q.headers.host}`);
 const b=JSON.stringify(d),e='"'+crypto.createHash('sha1').update(b).digest('hex')+'"';const h={'content-type':'application/json',etag:e,'cache-control':'no-cache',vary:'Accept'};
 if(q.headers['if-none-match']===e)return done(304,h);done(200,h,b)}).listen(PORT,'127.0.0.1');
