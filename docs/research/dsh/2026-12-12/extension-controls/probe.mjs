import {createRequire} from 'node:module'
import assert from 'node:assert/strict'
import {PassThrough} from 'node:stream'
const load=createRequire(process.argv[2]+'/package.json')
const d=name=>load('@deepseek-ai/dsh-'+name)
const {Context}=load('@deepseek-ai/cordis')
const ctx=new Context()
assert.equal(load("./package.json").version,"0.2.2-rc.1")
console.log(process.version,"seed",process.argv[3])
assert.equal(d('home-paths').dshHomePath('sessions'),process.cwd()+'/sessions')
const deadline=setTimeout(()=>{throw Error('probe timeout')},10000)
const calls=[]
let offline=false
const llm={
 listProviders:()=>[{id:'P'}],
 resolveCallConfig(c){if(c.model==='bad')throw Error('offline');return c},
 prepareCall(c){if(offline)throw Error('route expired');return {config:this.resolveCallConfig(c),async *stream(req){
  const gate=Promise.withResolvers()
  calls.push({req,gate})
  req.signal.addEventListener('abort',()=>gate.resolve(),{once:true})
  await gate.promise
  yield {type:'text-delta',index:0,text:'ok'};yield {type:'finish',reason:'stop'}
 }}}
}
const route=(model,reasoningEffort="high")=>({provider:"P",model,reasoningEffort})
let opened=false,opens=0
// This backend only supplies a restore seed. No disk or persistence listener.
ctx.provide("sessionPersistence",{open(id,mode){
 assert.equal(id,"R");assert.equal(mode,"write");assert(!opened);opened=true;opens++
 return {header:{version:4,id,createdAt:1,cwd:process.cwd(),isSeeded:false},inheritedEventCount:0,
 read:()=>({events:[{type:"model/selection",time:2,seq:0,data:route(process.argv[3])},
 {type:"permission/preset",time:3,seq:1,data:{preset:"read-only"}},
 {type:"sandbox/mode",time:4,seq:2,data:{mode:"read-only"}},
 {type:"approval/policy",time:5,seq:3,data:{policy:"ask"}}]}),
 async append(){},async close(){opened=false}}
}});ctx.provide('llm',llm)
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
await rpc('initialize',{cwd:process.cwd(),provider:'P',model:'A',approvalRequests:true,capabilities:{userQuestions:true}})
const send=text=>rpc('session/prompt',{contentBlocks:[{type:'text',text}]})
const events=[],created=[],errors=[]
ctx.on('agent/created',({agent})=>{created.push(agent)})
ctx.on('agent/error',({error})=>{errors.push(error)})
ctx.on('session/event',(s,e)=>events.push(e))
const tick=()=>new Promise(r=>setImmediate(r))
async function until(test){
 for(let j=0;j<500;j++){if(test())return;if(errors.length)throw errors[0];await tick()}
 throw Error('missing event '+events.at(-1)?.type)
}
await rpc('session/resume')
const a=ctx.agents.get('R')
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
const changed=events.filter(e=>e.type==='model/selection')
const seed=process.argv[3]
assert.equal(changed.length,Number(seed==='B'))
assert.deepEqual(a.model.current(),seed==='B'?{provider:'P',model:'A'}:route('A'))
assert.equal(created.length,1)
assert.equal(opens,1)
console.log('resume same root, one write handle; selection events',changed.length,'sessions path under isolated home')
await assert.rejects(rpc('session/resume'),/already open/)
for(const m of ['session/cancel','session/steer','model/select'])await assert.rejects(rpc(m),/unknown/i)

// Only the test harness implements this branch. The SDK receives all other methods.
const action=(op,p={})=>rpc('test/control',{op,...p})
function control({op,sessionId,selection,text,keepInbox,drop}){
 const live=ctx.agents.get(sessionId)
 if(live!==a)throw Error('stale')
 if(op==='stop')live.cancel({kind:'user'},{keepInbox})
 else if(op==='steer'){
  const msg=d('llm').createUserMessage({content:[{type:'text',text}],source:{kind:'user'}})
  live.steer(msg)
  return msg.id
 }else if(op==='select'){
  ctx.llm.resolveCallConfig(selection)
  live.model.select(selection)
  if(drop)peer.close()
 }else throw Error('unknown')
 return live.model.current()
}
const count=type=>events.filter(e=>e.type===type).length
const before=events.length
await assert.rejects(action('stop',{sessionId:'old'}),/stale/)
await assert.rejects(action('select',{selection:route('bad')}),/offline/)
await action('stop',{keepInbox:true})
assert.equal(events.length,before)
assert.equal(ctx.agents.list().length,1)
console.log('native cancel/steer/select unknown; duplicate resume rejected; stale/invalid/idle stop no event')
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
await check(1,1,1,'A',seed==='A'?'high':undefined,first.messageId)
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
const wake=await send('wake')
await check(5,4,1,'B','high',saved.messageId)
assert(calls[4].req.messages.some(m=>m.id===deferred))
assert(!calls[4].req.messages.some(m=>m.id===wake.messageId))
assert.equal(a.inbox.nextTurn[0].id,wake.messageId)
console.log('new prompt woke saved + deferred together; wake still queued')
await action('steer',{text:'discard'})
await action('stop',{keepInbox:false})
await a.whenIdle()
assert(!a.inbox.hasPending)
assert.equal(calls.length,5)
console.log('default stop cleared both queues')
const idle=await action('steer',{text:'idle-steer'})
await check(6,5,1,'B','high',idle)
calls[5].gate.resolve()
await a.whenIdle()
assert.equal(errors.length,0)
permissions()
await assert.rejects(approve(a),/outside an open turn/)
console.log('read-only + ask retained; idle approval rejected')
await action('select',{selection:route('A')})
// Force the narrow window after abort, before the driver has retired.
const race=await send('race')
await check(7,6,1,'A','high',race.messageId)
const during=d('llm').createUserMessage({content:[{type:'text',text:'after-abort'}],source:{kind:'user'}})
let target
calls[6].req.signal.addEventListener('abort',()=>{
 a.steer(during)
 target=a.inbox.nextTurn[0]?.id
},{once:true})
await action('stop',{keepInbox:true})
assert.equal(target,during.id)
await check(8,7,1,'A','high',during.id)
calls[7].gate.resolve()
await a.whenIdle()
console.log('steer during abort became next turn and woke driver')
await action('select',{selection:route('B','low')})
offline=true
const spliceCount=count('agent/inbox/spliced')
const stranded=await send('offline')
await a.whenIdle()
assert.equal(errors.length,1)
assert(stranded.messageId && count('agent/inbox/spliced')===spliceCount+2)
assert.match(errors[0].message,/route expired/)
assert.equal(calls.length,8)
assert(!a.inbox.hasPending)
assert(!events.some(e=>e.type==='user/message'&&e.data.id===stranded.messageId))
assert.equal(events.filter(e=>e.type==='turn/end').at(-1).data.reason.kind,'error')
console.log('route expired: receipt but no user message, turn error, no new stream')
// Raw selection has no availability check. This must never trigger a send.
a.model.select(route('bad'))
assert.equal(a.model.current().model,'bad')
assert.equal(calls.length,8)
console.log('unvalidated select accepts missing model without a request')
const n=count('model/selection')
await assert.rejects(action('select',{selection:route('A','low'),drop:true}),/closed/)
assert.equal(count('model/selection'),n+1)
assert.deepEqual(a.model.current(),route('A','low'))
assert.deepEqual(a.session.requestHeader().config,route('A'))
console.log('reply lost: one local selection A/low, last request A/high, no retry')
await server.shutdown()
assert(!opened && opens===1 && !ctx.agents.get('R'))
assert.throws(()=>control({op:'stop',sessionId:'R'}),/stale/)
t.close()
clearTimeout(deadline)
console.log('disposed; stale R denied')
