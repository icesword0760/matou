import {registerHooks} from 'node:module'
import {PassThrough} from 'node:stream'
import {readFileSync} from 'node:fs'
import {pathToFileURL} from 'node:url'
const paths=new Map()
for(const k of ['sdk-jsonrpc-server','sdk-protocol','commands','command-compact','user-questions','scope','commands/builtin','commands/brand']){
 const [name,part]=k.split('/'), dir=process.argv[2]+'/dsh-'+name
 if(JSON.parse(readFileSync(dir+'/package.json')).version!=='0.2.2-rc.1')throw Error(name)
 paths.set('@deepseek-ai/dsh-'+k,pathToFileURL(dir+'/lib/'+(part?'types/'+part:'index')+'.js').href)
}
const shim='data:text/javascript,'+encodeURIComponent(`
 export {randomUUID} from 'node:crypto'
 export const Context={filter:Symbol()},Service={init:Symbol()},Remote=(...args)=>args.length===1?()=>{}:undefined
 export class TypertRemoteService{constructor(ctx){this.ctx=ctx}}
 export class HarnessError extends Error{constructor(m,c,o){super(m,o);this.code=c}}
 export class ManualCompactionError extends Error{}
 export class AttachmentError extends Error{}
 export const admitEncodedImages=()=>{throw Error('unavailable')}, brandString=x=>x,ReasoningEffortId=brandString,SessionSeq=brandString,ToolCallId=brandString,SessionLogOffset=brandString,TOOL_OUTCOME_UNKNOWN='unknown',createUserMessage=m=>({...m,id:'msg'})
 export const z=new Proxy(()=>z,{get:()=>z})
 export default z
`)
registerHooks({resolve(k,c,next){
 if(['node:crypto','node:string_decoder','node:path','node:async_hooks'].includes(k))return next(k,c)
 if(paths.has(k))return {shortCircuit:true,url:paths.get(k)}
 if(k.startsWith('@deepseek-ai/')||k==='zod')return {shortCircuit:true,url:shim}
 throw Error(k)
}})
const load=k=>import('@deepseek-ai/dsh-'+k)
const {HarnessSdkJsonRpcServer}=await load('sdk-jsonrpc-server'),{JsonRpcLineTransport}=await load('sdk-protocol'),{CommandRuntime}=await load('commands'),compact=await load('command-compact'),{UserQuestionService}=await load('user-questions')
const log=(...x)=>console.log(...x.map(a=>JSON.stringify(a)))
const attempt=async p=>{try{return await p}catch(e){return e.code??e.message}}
async function run(model,enabled,effort){
 const input=new PassThrough(),output=new PassThrough(),t=new JsonRpcLineTransport(input,output),peer=new JsonRpcLineTransport(output,input)
 const listeners={},queue=[],wire=[],notices=[],select=[]
 let reply,release,count=0,undo
 const root={id:'R',session:{id:'R',append(type,data){ctx.emit('session/event',this,{type,data})}},status:'idle',model:{current:()=>({provider:'P',model:'A',reasoningEffort:'high'}),select:v=>select.push(v)},followup:m=>queue.push(m.content[0].text)}
 const child={id:'C',session:{id:'C'}}
 const ctx={get:k=>ctx[k],inject:()=>({dispose(){}}),events:{dispatch:()=>[]},logger:console,
 on(k,f){const set=listeners[k]??=new Set();set.add(f);return ()=>set.delete(f)},
 emit(k,...args){for(const f of listeners[k]??[])f(...args)},
 waterfall(_,k,...args){return [...listeners[k]][0](...args)},
 effect(f,label){const g=f(),ds=typeof g==='function'?[g]:[...g];const off=()=>ds.reverse().forEach(fn=>fn());if(label==='command-compact lifecycle')undo=off;return off},
 agents:{get:id=>({R:root,C:child})[id],roots:()=>[root],list:()=>[root,child],isOwnedBy:(id,p)=>id==='C'&&p===root,resume(o){if(o.resumeSessionId!=='R')throw Error();o.setup(ctx,root);return {agent:root,dispose(){}}}},
 llm:{listProviders:()=>[{id:'P'}],resolveCallConfig(){}},compaction:{compactNow(){count++;return null}}}
 const q=new UserQuestionService(ctx),server=new HarnessSdkJsonRpcServer(ctx,t)
 ctx.commands=new CommandRuntime(ctx);compact.apply(ctx)
 t.onRequest((m,p)=>server.handleRequest(m,p))
 peer.onRequest((m,p)=>{wire.push([m,p.sessionId,p.requestId]);return reply})
 peer.onNotification((m,p)=>notices.push([m,p.requestId,p.finishReason]))
 t.start();peer.start()
 const rpc=(m,p={})=>attempt(peer.request(m,{sessionId:'R',...p}))
 await peer.request('initialize',{cwd:process.cwd(),provider:'P',model,reasoningEffort:effort,approvalRequests:enabled,capabilities:{userQuestions:enabled}})
 log('resume',await rpc('session/resume'),select,notices.length)
 const questions=[{id:'q',question:'choose',options:[{label:'a'},{label:'b'}]}],ask=(agent,signal)=>attempt(q.ask({agent,signal,questions})),approval=(agent,signal)=>attempt(ctx.waterfall(null,'approval/request',{agent,signal,toolName:'test'},()=> 'next'))
 if(!enabled){log('off',await ask(root),await approval(root),wire.length);t.close();peer.close();return}
 const answer={answers:[{id:'q',selected:['a'],custom:'x'}]}
 reply=answer;log('root',await ask(root),'child',await ask(child),'stale',await ask({...root}),wire.length)
 reply={outcome:'allowed-once'};log('approval',await approval(root),await approval(child),wire.map(x=>x.slice(0,2)))
 reply={cancelled:true};log('dismiss',await ask(root))
 reply={answers:[]};log('empty',await ask(root))
 const hold=()=>{reply=new Promise(r=>release=r)},tick=()=>new Promise(r=>setImmediate(r))
 hold();const ac=new AbortController(),pending=ask(root,ac.signal);await tick()
 root.status='running'
 const send=(text,m='query')=>rpc('session/'+m,{contentBlocks:[{type:'text',text}]})
 log('busy+question',await send('next','prompt'),queue,notices.length)
 ac.abort();log('abort',await pending);release(answer);await tick();log('notice',notices.at(-1)?.[0],notices.at(-1)?.[1]===wire.at(-1)[2],t.pending.size)
 hold();log('timed',await attempt(q.askTimed({agent:root,questions},'T',15)));release(answer);await tick()
 hold();const ctrl=new AbortController(),ap=approval(child,ctrl.signal);await tick();const before=notices.length;ctrl.abort(Error('revoked'));log('approval abort',await ap,notices.length-before);release({outcome:'allowed-once'});await tick()
 root.status='idle'
 for(const [v,m] of [['/compact'],['/compact extra'],['/compact','prompt'],['/压缩']]){
 const start=notices.length,a=await send(v,m);log(m??'query',v,a.kind??a,a.execution?.result,count,queue.length,notices.slice(start).map(x=>x[0]==='session.query.completed'?x[2]:x[0]))}
 const original=ctx.commands.find(root,'compact')
 const guarded=()=>ctx.commands.find(root,'compact')===original?ctx.commands.execute(root,'/compact',[],new AbortController().signal):'blocked'
 log('guard-live',(await guarded()).result,count,queue.length)
 undo();log('guard-withdrawn',await guarded());log('withdrawn',await send('/compact'),count,queue.length)
 log('execute withdrawn',(await ctx.commands.execute(root,'/compact',[],new AbortController().signal))===undefined,queue.length)
 ctx.commands.register({name:'compact',definitionId:'@deepseek-ai/dsh-command-compact',description:'replacement',handler:()=>({kind:'success',text:'replacement'})})
 log('guard-same-id',await guarded());log('same id', (await send('/compact')).execution?.result,count,queue.length)
 for(const m of ['session/cancel','commands/execute','user-question/answer'])log(m,await rpc(m))
 hold();const last=ask(root);await tick()
 log('shutdown',await attempt(peer.request('shutdown',{})),await last,notices.at(-1)?.[0]);release(answer);await tick()
 t.close();peer.close()
}
await run('A',false);await run('A',false,'low');await run('B',true)
