import fs from 'node:fs'
import {createHash} from 'node:crypto'
function zeroWrite(before,after){assert.equal(after,before,'identity mismatch mutated disk')}
import {createRequire} from 'node:module'
import assert from 'node:assert/strict'
import {PassThrough} from 'node:stream'
import {fileURLToPath} from 'node:url'
const base=fileURLToPath(new URL('.',import.meta.url))
assert(process.cwd().startsWith(base))
assert(/^\.sample\.[a-zA-Z0-9]+\/[a-z]+$/.test(process.cwd().slice(base.length)))
assert.equal(process.env.HOME,process.cwd())
assert.equal(process.env.DSH_HOME,process.cwd())
assert.equal(process.version,'v24.13.0')
for(const k of ['session-persistence-jsonl','agent-loop','session','sdk-jsonrpc-server','command-compact','compaction-basic']){
 const path=process.argv[2]+'/node_modules/@deepseek-ai/dsh-'+k+'/package.json'
 assert.equal(JSON.parse(fs.readFileSync(path)).version,'0.2.2-rc.1')
}
const load=createRequire(process.argv[2]+'/package.json')
const d=name=>load('@deepseek-ai/dsh-'+name)
const {Context}=load('@deepseek-ai/cordis')
const ctx=new Context()
assert.equal(load("./package.json").version,"0.2.2-rc.1")
console.log(process.version,'DSH',load('./package.json').version,process.argv.slice(3).join(' '))
assert.equal(d('home-paths').dshHomePath('sessions'),process.cwd()+'/sessions')
const deadline=setTimeout(()=>{throw Error('probe timeout')},10000)
const calls=[]

const llm={
 listProviders:()=>[{id:'P'}],
 resolveCallConfig(c){if(c.model==='bad')throw Error('offline');return c},
 prepareCall(c){return {config:this.resolveCallConfig(c),async *stream(req){
  const gate=Promise.withResolvers()
  calls.push({req,gate})
  req.signal.addEventListener('abort',()=>gate.resolve(),{once:true})
  await gate.promise
  yield {type:'text-delta',index:0,text:'ok'};yield {type:'finish',reason:'stop'}
 }}}
}
const route=(model,reasoningEffort="high")=>({provider:"P",model,reasoningEffort})
const mode=process.argv[3]
const root=process.cwd()+'/sessions'
await ctx.plugin(d('session-persistence-jsonl'),{root,compression:'none'})
const store=ctx.sessionPersistence
const header={version:4,id:'R',createdAt:1,cwd:process.cwd(),isSeeded:false}
const matches=h=>Object.keys(binding.header).every(k=>h[k]===binding.header[k])&&!h.origin&&!h.parentSession
const restart=mode==='restart'
const scenario=process.argv[4]
const binding={card:'test',epoch:1,store:store.identity,header:{...header}}
if(!restart && mode!=='interrupted'){
 const seed=await store.create(header)
 await seed.append([{type:'model/selection',time:2,seq:0,data:route('A')},
  {type:'permission/preset',time:3,seq:1,data:{preset:'read-only'}},
  {type:'sandbox/mode',time:4,seq:2,data:{mode:'read-only'}},
  {type:'approval/policy',time:5,seq:3,data:{policy:'ask'}}])
 await seed.flush()
 await seed.close()
}
const files=()=>fs.readdirSync(root,{recursive:true}).filter(f=>f.endsWith('.jsonl')).sort()
const file=root+'/'+files()[0]
const raw=()=>fs.readFileSync(file,'utf8')
const hash=()=>createHash('sha256').update(raw()).digest('hex')
const disk=()=>raw().trimEnd().split('\n').slice(1).map(x=>JSON.parse(x))
const corrupt=()=>{
 const changed=raw().replace('"createdAt":1','"createdAt":9')
 assert.notEqual(changed,raw())
 fs.writeFileSync(file+'.new',changed,{flag:'wx'})
 fs.renameSync(file+'.new',file)
}
if(mode==='static')corrupt()
const initial=hash()
// Preflight uses a synthetic card, independent of the persisted header.
const request={card:'test',epoch:mode==='stale'?0:1,sessionId:'R'}
if(request.card!==binding.card||request.epoch!==binding.epoch||request.sessionId!==binding.header.id){
 assert.equal(mode,'stale')
 zeroWrite(initial,hash())
 console.log('reject stale epoch',initial,hash())
 process.exit(0)
}
const read=await store.open(request.sessionId,'read')
const valid=matches(read.header) && store.identity===binding.store
console.log('read',initial,'match',valid)
await read.close()
zeroWrite(initial,hash())
if(!valid){
 assert.equal(mode,'static')
 console.log('reject before resume',initial,hash())
 process.exit(0)
}
// Deterministic interleaving: replace only after closing the read handle, before acquiring any writer.
const negative=['race','torn','migration','interrupted','publish'].includes(mode)
if(negative){
 corrupt()
 if(mode==='torn')fs.appendFileSync(file,'{"type":"partial')
 if(mode==='migration'||mode==='publish'){
  fs.writeFileSync(file,raw().replace('"version":4','"version":3'))
  fs.renameSync(file,file.replace(/v4\.jsonl$/,'v3.jsonl'))
 }
}
const source=mode==='migration'||mode==='publish'?file.replace(/v4\.jsonl$/,'v3.jsonl'):file
const sourceHash=()=>createHash('sha256').update(fs.readFileSync(source)).digest('hex')
const before=sourceHash()
const stamp=()=>fs.existsSync(file)?hash():'absent'
const preOpen=stamp()
if(mode==='publish'){
 const writer=await store.open('R','write')
 assert(!matches(writer.header))
 assert.equal(preOpen,'absent')
 assert.equal(disk().length,4)
 console.log('write-open only',before,'->',stamp(),'source retained',sourceHash()===before)
 await writer.close()
 process.exit(0)
}
// Only complete newline-terminated records count before torn-tail repair.
const lengthBefore=fs.readFileSync(source,'utf8').split('\n').length-2
let summaries=0
llm.stream=async function*(o){
 assert.equal(o.purpose,'compaction')
 summaries++
 yield {type:'text-delta',index:0,text:'synthetic summary'}
 yield {type:'finish',reason:{kind:'stop'}}
}
ctx.provide('llm',llm)
ctx.provide('tokenMeter',{
 measure:s=>({nodes:s.surface.nodes.map(seq=>({seq,tokens:500,heuristicTokens:500}))}),
 estimateMessage:()=>50
})
const commands=new (d('commands').CommandRuntime)(ctx)
new (d('compaction-basic').BasicCompactionEngine)(ctx,{auto:false})
await ctx.plugin(d('command-compact'))
for(const k of ['session','session-projection','agent','system-prompt','tools','tool-executor-native','agent-loop','user-questions']){
 await ctx.plugin(d(k).default??d(k),{})
}
ctx.provide('shell',{sandboxMode:'workspace-write'})
await ctx.plugin(d('sandbox-policy').default,{mode:'workspace-write'})
await ctx.plugin(d('user-approval').default,{policy:'ask'})
await ctx.plugin(d('permission-presets').default,{presets:{'read-only':{sandbox:'read-only',approval:'ask'},'workspace-write':{sandbox:'workspace-write',approval:'ask'}}})
const {JsonRpcLineTransport}=d('sdk-protocol')
const i=new PassThrough(),o=new PassThrough()
const t=new JsonRpcLineTransport(i,o),peer=new JsonRpcLineTransport(o,i)
const server=new (d('sdk-jsonrpc-server').HarnessSdkJsonRpcServer)(ctx,t)
t.onRequest((m,p)=>m==="test/control"?control(p):server.handleRequest(m,p))
const notices=[],wire=[]
let reply
peer.onNotification((m,p)=>notices.push({m,p}))
peer.onRequest((m,p)=>{wire.push({m,p});return reply})
t.start();peer.start()
const rpc=(m,p={})=>peer.request(m,{sessionId:'R',...p})
await rpc('initialize',{cwd:process.cwd(),provider:'P',model:restart||mode==='interrupted'?'B':'A',approvalRequests:true,capabilities:{userQuestions:true}})
const send=text=>rpc('session/prompt',{contentBlocks:[{type:'text',text}]})
const events=[],created=[],errors=[]
ctx.on('agent/created',({agent})=>{created.push(agent)})
ctx.on('agent/error',({error})=>{errors.push(error)})
ctx.on('session/event',(s,e)=>events.push(e))
const tick=()=>new Promise(r=>setImmediate(r))
async function until(test){
 for(let j=0;j<50000;j++){if(test())return;if(errors.length)throw errors[0];await tick()}
 throw Error('missing event '+events.at(-1)?.type)
}
assert.equal(ctx.sessionPersistence.identity,binding.store)
assert.equal(binding.header.id,'R')
await rpc('session/resume')
const a=ctx.agents.get('R')
if(negative){
 const returned=stamp()
 assert(!matches(a.session.header))
 assert.notEqual(returned,preOpen)
 assert.equal(a.session.header.createdAt,9)
 assert.equal(disk().at(-1).type,'session/end-seed')
 assert.equal(calls.length,0)
 await server.shutdown()
 t.close();peer.close()
 const after=hash()
 console.log({before,preOpen,returned,after,suffix:disk().slice(lengthBefore).map(e=>e.type),sourceRetained:before===sourceHash()})
 assert.deepEqual(disk().slice(lengthBefore).map(e=>e.type),mode==='interrupted'?['step/end','turn/end','session/end-seed']:['session/end-seed'])
 assert.throws(()=>zeroWrite(preOpen,after),/identity mismatch/)
 clearTimeout(deadline)
 process.exit(0)
}
assert(a && a===created[0] && a===ctx.agents.roots()[0])
function permissions(){
 const policy=ctx.sandboxPolicy.resolve({session:a.session})
 assert.equal(policy.workspaceRoot,process.cwd())
 assert.equal(policy.mode,'read-only')
 assert.equal(ctx.approval.effectivePolicy(a.session),'ask')
 assert.equal(ctx.permissionPresets.current(a.session),'read-only')
 assert(!events.some(e=>['permission/preset','approval/policy','sandbox/mode'].includes(e.type)))
}
permissions()
assert(matches(a.session.header))
const trusted=commands.find(a,'compact')
assert(trusted)

// Only the test harness implements this branch. The SDK receives all other methods.
const action=(op,p={})=>rpc('test/control',{op,...p})
function control({op,sessionId,selection,text,keepInbox}){
 const live=ctx.agents.get(sessionId)
 if(live!==a)throw Error('stale')
 if(op==='compact'){
  assert.equal(commands.find(live,'compact'),trusted)
  return commands.execute(live,'/compact',[],new AbortController().signal)
 }
 if(op==='stop')live.cancel({kind:'user'},{keepInbox})
 else if(op==='steer'){
  const msg=d('llm').createUserMessage({content:[{type:'text',text}],source:{kind:'user'}})
  live.steer(msg)
  return msg.id
 }else if(op==='select'){
  ctx.llm.resolveCallConfig(selection)
  live.model.select(selection)
 }else throw Error('unknown')
 return live.model.current()
}
const count=type=>events.filter(e=>e.type===type).length
const pendingCounts=()=>[a.inbox.nextTurn.length,a.inbox.nextStep.length]
const checkpoint=async label=>{
 await ctx.sessions.flush(a.session)
 console.log(label,'pending',pendingCounts(),'calls',calls.length,'disk',hash(),'tail',disk().slice(-6).map(e=>e.type).join(','))
}
if(!restart){
 async function check(n,turn,step,model,effort,id){
  await until(()=>calls.length===n)
  const req=calls[n-1].req
  assert.deepEqual(events.filter(e=>e.type==='step/start').at(-1).data,{turn,step})
  assert.equal(req.sessionId,'R')
  assert.equal(req.model,model)
  assert.equal(req.reasoningEffort,effort)
  assert.deepEqual(a.session.requestHeader().config,{provider:'P',model,...effort?{reasoningEffort:effort}:{}})
  assert.equal(req.messages.filter(m=>m.id===id).length,1)
  console.log('request',turn,step,model,effort??'unset',req.messages.find(m=>m.id===id).content[0].text)
 }
 const first=await send('start')
 await check(1,1,1,'A','high',first.messageId)
 const questions=[{id:'q',question:'choose',options:[{label:'a'},{label:'b'}]}]
 const ask=(agent,signal)=>ctx.userQuestions.ask({agent,signal,questions})
 const approve=(agent,signal)=>ctx.approval.request({agent,signal,toolName:'test',callId:'one'})
 const answer={answers:[{id:'q',selected:['a'],custom:'x'}]}
 const stale={id:a.id,session:a.session}
 await assert.rejects(ask(stale),e=>e.code==='CALLER_NOT_LIVE')
 assert.equal(await ctx.waterfall(null,'approval/request',{agent:stale,toolName:'test'},()=> 'next'),'next')
 assert.equal(wire.length,0)
 const pending=Promise.withResolvers()
 reply=pending.promise
 const q=ask(a,calls[0].req.signal)
 await until(()=>wire.length===1)
 const next=await send('queued')
 const steer=await action('steer',{text:'interrupt'})
 assert.equal(a.inbox.nextTurn[0].id,next.messageId)
 assert.equal(a.inbox.nextStep[0].id,steer)
 assert.deepEqual(await action('select',{selection:route('B','low')}),route('B','low'))
 assert.equal(a.session.requestHeader().config.model,'A')
 assert.equal(calls.length,1)
 pending.resolve(answer)
 assert.deepEqual(await q,answer)
 reply={outcome:'allowed-once'}
 assert.equal(await approve(a,calls[0].req.signal),'allowed-once')
 assert.deepEqual(wire.map(x=>[x.m,x.p.sessionId]),[['user-question/ask','R'],['approval/request','R']])
 calls[0].gate.resolve()
 await check(2,1,2,'B','low',steer)
 assert(!calls[1].req.messages.some(m=>m.id===next.messageId))
 await action('select',{selection:route('B')})
 calls[1].gate.resolve()
 await check(3,2,1,'B','high',next.messageId)
 calls[2].gate.resolve()
 await a.whenIdle()
 assert.equal(count('turn/end'),2)
 console.log('root question answered + approval allowed once; stale object excluded')
 const busy=await send('busy')
 await check(4,3,1,'B','high',busy.messageId)
 if(mode==='midturn'){
  await checkpoint('exit running')
  process.exit(0)
 }
 const signal=calls[3].req.signal
 const late=Promise.withResolvers(),lateGrant=Promise.withResolvers()
 reply=late.promise
 const rejected=assert.rejects(ask(a,signal),e=>e.code==='ASK_ABORTED')
 await until(()=>wire.length===3)
 reply=lateGrant.promise
 const revoked=approve(a,signal)
 await until(()=>wire.length===4)
 const saved=await send('saved')
 const deferred=await action('steer',{text:'deferred'})
 await action('stop',{keepInbox:true})
 await Promise.all([a.whenIdle(),rejected,revoked])
 assert.equal(await revoked,'cancelled')
 assert.deepEqual(events.filter(e=>e.type==='approval/decided').map(e=>e.data.outcome),['allowed-once','cancelled'])
 late.resolve(answer)
 lateGrant.resolve({outcome:'allowed-once'})
 await tick()
 assert(signal.aborted)
 assert.deepEqual(events.filter(e=>e.type==='approval/asked').map(e=>e.data.id),
  events.filter(e=>e.type==='approval/decided').map(e=>e.data.id))
 assert.equal(events.filter(e=>e.type==='turn/end').at(-1).data.reason.kind,'aborted')
 assert.equal(a.status,'idle')
 assert.equal(a.inbox.nextStep[0].id,deferred)
 assert.equal(a.inbox.nextTurn[0].id,saved.messageId)
 assert.equal(calls.length,4)
 assert(notices.some(x=>x.m==='user-question.cancelled'&&x.p.requestId===wire[2].p.requestId))
 console.log('stop aborted question + approval; idle with both queues retained, no wake')
 await checkpoint('stopped')
 assert.deepEqual(disk().filter(e=>e.type==='agent/inbox/spliced').slice(-2).map(e=>e.data.inserted[0].id),[saved.messageId,deferred])
 assert(!disk().some(e=>e.type==='user/message'&&[saved.messageId,deferred].includes(e.data.id)))
 if(mode==='combo'){
  const result=await action('compact')
  assert.equal(result.result.kind,'success')
  assert.equal(summaries,1)
  assert.equal(calls.length,4)
  assert.deepEqual(pendingCounts(),[1,1])
  console.log('compact',result.result.kind,summaries)
  await checkpoint('compacted')
 }
 if(mode==='drop'||mode==='retry'){
  peer.close();t.close()
  process.exit(0)
 }
}else{
 await checkpoint('restarted')
 assert.deepEqual(a.model.current(),route('B'))
 const summaryCount=disk().filter(e=>e.type==='compaction/summary').length
 assert.equal(summaryCount,Number(scenario==='combo'))
 assert.equal(Array.from({length:a.session.seq},(_,n)=>a.session.eventAt(n)).filter(e=>e.type==='compaction/summary').length,summaryCount)
 assert.equal(calls.length,0)
 console.log('B high read-only ask; summaries',summaryCount)
}
if(mode==='same'||restart){
 const kept=['same','drop','retry'].includes(scenario)
 assert.deepEqual(pendingCounts(),kept?[1,1]:[0,0])
 const start=calls.length
 const input=scenario==='retry'?'saved':'wake'
 const issued=await send(input)
 // Count each ID on first model exposure only, since requests carry prior history.
 const known=new Set(),batches=[]
 await until(()=>calls.length>start)
 for(let n=start;n<calls.length;n++){
  assert(n<start+4)
  const request=calls[n].req
  const fresh=[]
  for(const m of request.messages){
   const text=m.content?.[0]?.text
   if(m.role!=='user'||!['saved','deferred','wake'].includes(text)||known.has(m.id))continue
   known.add(m.id)
   fresh.push(text)
  }
  batches.push(fresh)
  calls[n].gate.resolve()
  await until(()=>calls.length>n+1||a.status==='idle')
 }
 await a.whenIdle()
 await checkpoint('after input')
 const posted=disk().filter(e=>e.type==='user/message' && known.has(e.data.id))
 const labels=posted.map(e=>e.data.content[0].text)
 console.log('new IDs per request',JSON.stringify(batches),'disk',labels.join(','),'calls',calls.length-start)
 assert(known.has(issued.messageId))
 assert.deepEqual(batches,kept?[['deferred','saved'],[input]]:[[input]])
 assert.deepEqual(labels,batches.flat())
 assert.deepEqual(pendingCounts(),[0,0])
}
const boundary=disk().length
if(mode==='combo'){
 await assert.rejects(rpc('session/close'),/unknown/i)
 await assert.rejects(rpc('session/resume'),/already open/)
 await rpc('shutdown')
 await assert.rejects(rpc('session/resume'),/shutting down/)
 console.log('same wire: close unknown, duplicate resume denied, shutdown then resume denied')
}else await server.shutdown()
t.close();peer.close()
assert(!ctx.agents.get('R'))
assert.equal(errors.length,0)
const cleared=disk().slice(boundary).map(e=>[e.type,e.data.target,e.data.removedCount])
console.log('closed',hash(),JSON.stringify(cleared))
assert.deepEqual(cleared,['clean','combo'].includes(mode)?
 [['agent/inbox/spliced','next-step',1],['agent/inbox/spliced','next-turn',1]]:[])
clearTimeout(deadline)
