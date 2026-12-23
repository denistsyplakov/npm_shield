use std::{time::Instant,borrow::Cow};use indexmap::IndexMap;use serde_json::value::RawValue;use sha2::{Digest,Sha256};
type M<'a>=IndexMap<Cow<'a,str>,&'a RawValue>;
const F:&[&str]=&["name","version","deprecated","dependencies","optionalDependencies","devDependencies","bundleDependencies","peerDependencies","peerDependenciesMeta","bin","directories","dist","engines","cpu","os","libc","funding"];
fn main(){for f in std::env::args().skip(1){let b=std::fs::read(&f).unwrap();
 for abb in [false,true]{let t=Instant::now();let mut top:M=serde_json::from_slice(&b).unwrap();let vs:M=serde_json::from_str(top["versions"].get()).unwrap();let p=t.elapsed();
 let mut out:IndexMap<Cow<str>,Box<RawValue>>=IndexMap::new();let n=vs.len();
 for (i,(v,r)) in vs.into_iter().enumerate(){if i+5>n{continue}
  let mut m:M=serde_json::from_str(r.get()).unwrap();if abb{m.retain(|k,_|F.contains(&k.as_ref()));}
  out.insert(v,serde_json::value::to_raw_value(&m).unwrap());}
 let vr=serde_json::value::to_raw_value(&out).unwrap();top.insert("versions".into(),&vr);if abb{top.retain(|k,_|["name","versions","dist-tags"].contains(&k.as_ref()));}
 let o=serde_json::to_vec(&top).unwrap();let h=Sha256::digest(&o);
 println!("{} abb={} in={} out={} parse={:?} total={:?} {:02x}",f,abb,b.len(),o.len(),p,t.elapsed(),h[0]);}}
 let _=std::fs::remove_file("t.db");let mut c=rusqlite::Connection::open("t.db").unwrap();c.execute_batch("pragma journal_mode=wal;pragma synchronous=normal;create table h(p text,v text,t int,primary key(p,v));").unwrap();
 for r in 0..3{let t=Instant::now();let x=c.transaction().unwrap();{let mut s=x.prepare("insert into h values('next',?1,?2) on conflict(p,v) do update set t=?2").unwrap();for i in 0..4102{s.execute((format!("1.0.{i}"),r)).unwrap();}}x.commit().unwrap();println!("sqlite 4102 upserts {:?}",t.elapsed());}}
