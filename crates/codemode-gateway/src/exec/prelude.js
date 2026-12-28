// The globals an app's own script tool gives its scripts, built on the Worker's one relay call. exec.rs joins these
// lines into one, so the script's first line stays line 1: no trailing comments, and every statement ends itself.
const __codemode=await(async(names,load)=>{
const relay=tools.call,sleep=tools.wait,str=JSON.stringify,parse=JSON.parse,now=Date.now;
const stop={},queue=[],timers=new Map(),armed=[],stored=new Map(),writes={};
let items=[],held=false,ended=false,over=false,used=0,open=0,serial=0;
const send=async(m)=>{used++;return parse((await relay('app','call',m)).structuredContent.j);};
const take=(m)=>{if(items.length){m.o=items;items=[];}return m;};
// An output call stays open until the app wants the output: it costs one call per look, not one per text().
const flush=()=>{
if(held||ended||over||!items.length||used>=100)return;
held=true;
send(take({})).then(()=>{held=false;flush();},()=>{held=false;over=true;items=[];});
};
const put=(item)=>{if(ended||over)return;items.push(item);Promise.resolve().then(flush);};
const plain=(v)=>{
if(typeof v==='string')return v;
try{const s=str(v);if(s!==undefined)return s;}catch{}
return String(v);
};
const describe=(e)=>{
let s;
try{s=e instanceof Error?String(e)+(e.stack?'\n'+e.stack:''):plain(e);}catch{s='the script threw a value with no text';}
return s.slice(0,8000);
};
const done=async(failed)=>{
if(ended)return;
ended=true;
const m=take({d:1,w:writes});
if(over)m.e='The script made more output than one script may (1 MiB); the rest was dropped.';
if(failed)m.e=describe(failed[0]);
try{await send(m);}catch{
try{await send({d:1,e:m.e??'The output or the stored values of the script are over the limit of one script (1 MiB).'});}catch{}
}
};
// Six app calls at once: the open output call and the last call keep the other two places.
const pump=()=>{
while(!ended&&open<6&&queue.length){
const q=queue.shift();
if(used>=126){q.reject(new Error('This script has used its 128 calls. Continue in another script.'));continue;}
open++;
const m=take({t:q.t});
if(q.a!==undefined)m.a=q.a;
send(m).then((r)=>{
open--;
if(ended)return;
if('e' in r)q.reject(new Error(r.e));else q.resolve(r.v);
pump();
},(e)=>{
open--;
if(ended)return;
if(m.o)items=m.o.concat(items);
q.reject(new Error(e.message));
pump();
});
}
};
const callable={};
names.forEach((name,t)=>{
if(Object.hasOwn(callable,name))return;
callable[name]=(input)=>new Promise((resolve,reject)=>{
const a=input===undefined?undefined:str(input);
queue.push({t,a,resolve,reject});
pump();
});
});
const fire=async()=>{
const at=now();
const due=[...timers].filter(([,t])=>t.at<=at).sort((a,b)=>a[1].at-b[1].at||a[0]-b[0]);
for(const [id,t] of due){
if(ended)return;
if(!timers.delete(id))continue;
try{t.run(...t.args);}catch(e){if(e!==stop)await done([e]);return;}
await null;
}
arm();
};
// A wait cannot be taken back, so none lasts over a second: a script that ended is not kept long.
const arm=()=>{
if(ended||!timers.size)return;
const at=now();
let next=Infinity;
for(const t of timers.values())next=Math.min(next,t.at);
const ms=Math.min(Math.max(Math.ceil(next-at),0),1000),until=at+ms;
if(armed.length>=4||armed.some((a)=>a<=until))return;
armed.push(until);
sleep(ms).then(()=>{armed.splice(armed.indexOf(until),1);return fire();});
};
const dataUrl=(url,what)=>{
if(typeof url!=='string'||!url.startsWith('data:'))throw new Error(what+' expects a base64-encoded data: URL');
return url;
};
const media=(v,what,key)=>{
if(typeof v==='string')return dataUrl(v,what);
if(v&&typeof v==='object'){
if(typeof v[key]==='string')return dataUrl(v[key],what);
if(v.type===what&&typeof v.data==='string'){
return v.data.startsWith('data:')?v.data:'data:'+(v.mimeType??v.mime_type??'application/octet-stream')+';base64,'+v.data;
}
}
throw new Error(what+' expects a data: URL, an object with '+key+', or one '+what+' block of an MCP result');
};
const image=(v,detail)=>{
const i=media(v,'image','image_url');
const d=detail??(typeof v==='object'?v.detail??v._meta?.['codex/imageDetail']:undefined)??undefined;
if(d!==undefined&&!['auto','low','high','original'].includes(d))throw new Error('image detail must be auto, low, high or original');
put(d===undefined?{i}:{i,q:d});
};
const key=(k)=>{if(typeof k!=='string')throw new TypeError('the key of a stored value must be a string');return k;};
const all=[];
if(load){
const r=await send({s:1});
all.push(...r.v.all);
for(const k of Object.keys(r.v.stored))stored.set(k,r.v.stored[k]);
}
delete globalThis.console;
Object.assign(globalThis,{
tools:Object.freeze(callable),
ALL_TOOLS:all,
text:(v)=>put({t:plain(v)}),
image,
audio:(v)=>put({a:media(v,'audio','audio_url')}),
generatedImage:(r)=>{image(r);if(typeof r?.output_hint==='string'&&r.output_hint)put({t:r.output_hint});},
store:(k,v)=>{
const s=str(v);
if(s===undefined)throw new TypeError('a stored value must be JSON');
stored.set(key(k),s);
writes[k]=s;
},
load:(k)=>{const s=stored.get(key(k));return s===undefined?undefined:parse(s);},
notify:(v)=>{if(!ended&&used<126)send({n:plain(v)}).catch(()=>{});},
yield_control:()=>{if(!ended&&!over&&used<126)send(take({y:1})).catch(()=>{over=true;});},
setTimeout:(run,delay,...args)=>{
if(typeof run!=='function')throw new TypeError('setTimeout expects a function');
const id=++serial;
timers.set(id,{run,args,at:now()+Math.max(Number(delay)||0,0)});
arm();
return id;
},
clearTimeout:(id)=>{timers.delete(id);},
exit:()=>{done();throw stop;},
});
return{done,stop};
})
