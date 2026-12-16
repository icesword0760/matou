import {createRequire} from 'node:module'
import assert from 'node:assert/strict'
const pkg=process.argv[2]
assert.equal(process.version,'v24.13.0')
const req=createRequire(pkg+'/package.json')
const load=name=>req('@deepseek-ai/'+name)
const {Context}=load('cordis')
const sdk=load('dsh-sdk-jsonrpc-server')
const {JsonRpcLineTransport}=load('dsh-sdk-protocol')
const {composeEntries,loadOverlayPatches}=load('dsh-app-boot')
const {provideCmdline}=load('dsh-cmdline')
const version='0.2.2-rc.1'
assert.equal(req(pkg+'/package.json').version,version)
assert.equal(load('cordis/package.json').version,'4.1.0')
const layers=['base','sdk-app'].map(n=>loadOverlayPatches('dsh',pkg+'/node_modules/@deepseek-ai/dsh-'+n+'/cordis.patch.yml'))
const rows=composeEntries(layers)
const serverId='sdk-jsonrpc-server'
const row=rows.find(r=>r.id===serverId)
assert.deepEqual(row.inject,['sdkAppStartup','loader'])
assert.equal(req(row.name).apply,sdk.apply)
const patched=composeEntries([...layers,[{id:serverId,disabled:true},{insert:[{id:'local',name:'local'}]}]])
assert.equal(patched.find(r=>r.id===serverId).disabled,true)
assert.ok(patched.some(r=>r.id==='local'))
const mode=process.argv[3]
const epoch=Number(process.argv[4])
const {createUserMessage}=load('dsh-llm')
let compactCalls=0,prepared
for(const n of ['sdk-jsonrpc-server','sdk-protocol','app-boot','cmdline','llm','command-compact']){
  assert.equal(req(pkg+'/node_modules/@deepseek-ai/dsh-'+n+'/package.json').version,version)
}
const ctx=new Context()
const log=(...args)=>console.error(...args)
let disposed=0
ctx.on('agent/disposed',()=>{disposed++},{global:true})
let opens=0, closes=0, writes=0, observed, answered=false, active=false
const events=[{seq:0,time:1,type:'model/selection',data:{provider:'P',model:'A',reasoningEffort:'high'}}]
ctx.provide('llm',{listProviders:()=>[{id:'P'}],resolveCallConfig:()=>({})})
ctx.provide('systemPrompt',{variable(){}})
ctx.provide('tools',{resolve:({modelSelection,signal})=>new Promise((_,reject)=>{
  prepared=modelSelection.model
  signal.addEventListener('abort',()=>reject(signal.reason),{once:true})
})})
ctx.provide('compaction',{async compactNow(a){
  assert.equal(a,observed)
  compactCalls++
  return null
}})
ctx.provide('workingDirectory',{})
ctx.provide('loader',{await:async()=>{}})
ctx.provide('sessionPersistence',{async open(id,access){
  opens++
  assert.equal(access,'write')
  if(id!=='R')throw Error('missing fixture')
  assert.equal(opens,1)
  return {header:{cwd:process.cwd(),createdAt:1,...mode==='child'?{origin:'subagent'}:{}},
    read:async()=>({events:structuredClone(events)}),append:async batch=>{assert.deepEqual(batch.map(e=>e.type),['session/end-seed']);writes+=batch.length},close:async()=>{closes++}}
}})
provideCmdline(ctx,{args:[],exit:()=>process.exit(2),ready:{onReady(){return ()=>{}}}})
for(const n of ['session','session-projection','agent','agent-loop','user-questions','commands','command-compact','sdk-app']){
  const name='@deepseek-ai/dsh-'+n
  assert.ok(rows.some(r=>r.name===name && !r.disabled))
  assert.equal(req(pkg+'/node_modules/'+name+'/package.json').version,version)
  const mod=load('dsh-'+n)
  await ctx.plugin(mod.default??mod)
}
assert.equal(ctx.sdkAppStartup.accepted,true)
const resolveOwned=id=>ctx.waterfall('schedule/resolve-agent',id,()=>{throw Error('no owner')})
ctx.on('agent/created',({agent,source})=>{
  assert.equal(source,'resume')
  assert.equal(agent.id,'R')
  assert.equal(observed,undefined)
  observed=agent
  setImmediate(async()=>{
    assert.equal(ctx.agents.get('R'),agent)
    assert.equal(await resolveOwned('R'),agent)
    assert.ok(ctx.agents.roots().includes(agent))
    assert.equal(agent.model.current().reasoningEffort,'high')
    if(mode==='child'){
      assert.equal(agent.session.header.origin,'subagent')
      log('origin=subagent runtimeRoot=true')
      return
    }
    const questions=[{id:'q',question:'choose',options:[{label:'a'},{label:'b'}]}]
    const answer=await ctx.userQuestions.ask({agent,questions})
    assert.deepEqual(answer,{answers:[{id:'q',selected:['a']}]})
    const approval=await ctx.waterfall('approval/request',{agent,toolName:'test'},()=> 'next')
    assert.equal(approval,'allowed-once')
    answered=true
    log('sameAgent=true question=a approval=allowed-once')
  })
},{global:true})
await ctx.plugin({name:'observer',inject:['sdkSessionActivation'],apply(c){
  assert.equal(c.root,ctx)
  assert.deepEqual(Object.keys(c.sdkSessionActivation),['ready'])
  active=true
}})
assert.equal(active,false)
function verify(){
  assert.equal(process.stdin.listenerCount('data'),0)
  assert.equal(disposed,1)
  assert.equal(opens,1)
  assert.equal(closes,1)
  assert.equal(writes,1)
  assert.ok(observed)
  assert.equal(answered,mode!=='child')
  assert.equal(compactCalls,mode==='local'?1:0)
  log('release readers=0 disposed=1 opens=1 closes=1 append=end-seed')
}
if(mode==='default'){
  process.on('exit',verify)
  await ctx.plugin(sdk,{maxTokensAsSuccess:true})
}else{
  await ctx.plugin({name:'local',inject:[...sdk.inject,...row.inject,'commands'],apply(c){
    const wire=new JsonRpcLineTransport(process.stdin,process.stdout)
    const server=new sdk.HarnessSdkJsonRpcServer(c,wire,{maxTokensAsSuccess:true})
    c.provide('sdkSessionActivation',{ready:true})
    let bound,command,closed=false
    wire.onRequest(async(method,p)=>{
      if(closed)throw Error('closed')
      if(method.startsWith('local/')){
        const a=bound
        if(!a||p.card!=='X'||p.epoch!==epoch||p.sessionId!=='R'||a.session.header.origin==='subagent'
          ||c.agents.get('R')!==a||!c.agents.roots().includes(a))throw Error('unbound')
        if(method==='local/compact'){
          if(!command||c.commands.find(a,'compact')!==command)throw Error('unavailable')
          const execution=await c.commands.execute(a,'/compact',[],new AbortController().signal)
          assert.equal(a.inbox.hasPending,false)
          return execution.result
        }
        if(method==='local/steer'){
          assert.equal(a.status,'running')
          assert.equal(prepared,'B')
          const message=createUserMessage({content:[{type:'text',text:'hint'}],source:{kind:'user'}})
          a.steer(message)
          assert.equal(a.inbox.nextStep[0].id,message.id)
          return {prepared,queued:a.inbox.nextStep.length}
        }
        if(method==='local/stop'){
          a.cancel({kind:'user'},{keepInbox:true})
          await a.whenIdle()
          return {status:a.status,remaining:a.inbox.nextStep.length}
        }
        if(method!=='local/select')throw Error('unsupported')
        a.model.select({provider:'P',model:'B'})
        return a.model.current()
      }
      if(method==='initialize')await c.loader.await()
      if(method==='shutdown'){closed=true;bound=undefined}
      const result=await server.handleRequest(method,p)
      if(method==='session/resume'&&!closed&&p.sessionId==='R'){
        const a=c.agents.get('R')
        assert.ok(a && a===observed && a===await resolveOwned('R'))
        if(!closed){bound=a;command=c.commands.find(a,'compact')}
      }
      if(method==='shutdown')setImmediate(async()=>{
        await wire.flush()
        assert.equal(c.agents.list().length,0)
        await ctx.fiber.dispose()
        verify()
        process.exit(0)
      })
      return result
    })
    c.effect(()=>{
      wire.start()
      return async()=>{await server.shutdown();wire.close()}
    })
  }})
}
await new Promise(r=>setImmediate(r))
assert.equal(active,true)
assert.equal(process.stdin.listenerCount('data'),1)
log('ready activation=ready readers=1')
