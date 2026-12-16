import {createRequire} from 'node:module'
import assert from 'node:assert/strict'
const req=createRequire(process.argv[2]+'/package.json')
const {HarnessSdkJsonRpcServer}=req('@deepseek-ai/dsh-sdk-jsonrpc-server')
const {JsonRpcLineTransport}=req('@deepseek-ai/dsh-sdk-protocol')
const {createUserMessage}=req('@deepseek-ai/dsh-llm')
export const name='local'
export const inject=['agents','workingDirectory','commands','sessionPersistence','fixtureBinding']
export function apply(c){
  assert.equal(c.loader.locate(c.fiber),'include:local')
  const wire=new JsonRpcLineTransport(process.stdin,process.stdout)
  const server=new HarnessSdkJsonRpcServer(c,wire,{maxTokensAsSuccess:true})
  c.provide('sdkSessionActivation',{ready:true})
  const b=c.fixtureBinding
  let state='new',bound,command
  function match(h){
    return h.id===b.id && h.cwd===b.cwd && h.createdAt===b.createdAt &&
      h.version===4 && h.origin===undefined && h.parentSession===undefined && h.isSeeded===false
  }
  const card=p=>p.card===b.card&&p.epoch===b.epoch&&p.sessionId===b.id
  function live(a){
    return a && c.agents.get(b.id)===a && c.agents.roots().includes(a) && match(a.session.header)
  }
  async function resume(p){
    if(state!=='ready')throw Error('blocked')
    state='checking'
    try{
      if(!card(p))throw Error('card')
      const store=c.sessionPersistence
      if(store.identity!==b.store)throw Error('store')
      const handle=await store.open(b.id,'read')
      try{
        if(handle.id!==b.id||!match(handle.header))throw Error('identity')
      }finally{await handle.close()}
      if(state!=='checking'||c.sessionPersistence.identity!==b.store)throw Error('changed')
      const result=await server.handleRequest('session/resume',{sessionId:b.id})
      const a=c.agents.get(b.id)
      if(!live(a))throw Error('post-open-mismatch')
      const owned=await c.waterfall('schedule/resolve-agent',b.id,()=>{throw Error('no owner')})
      if(state!=='checking'||a!==owned||!live(a))throw Error('ownership')
      command=c.commands.find(a,'compact')
      bound=a
      state='bound'
      return result
    }catch(error){
      if(state==='checking')state='failed'
      throw error
    }
  }
  wire.onRequest(async(method,p={})=>{
    if(state==='closed')throw Error('closed')
    if(method==='shutdown'){
      state='closed'
      bound=undefined
      const result=await server.handleRequest(method,p)
      setImmediate(async()=>{
        await wire.flush()
        assert.equal(c.agents.list().length,0)
        await c.root.fiber.dispose()
        process.exit(0)
      })
      return result
    }
    if(method==='initialize'&&state==='new'){
      state='starting'
      if(p.cwd!==b.cwd||p.provider!=='P'||p.model!=='A'||p.reasoningEffort!==undefined)throw Error('route')
      await c.loader.await()
      const result=await server.handleRequest(method,p)
      if(state==='starting')state='ready'
      return result
    }
    if(method==='session/resume')return resume(p)
    const a=bound
    if(state!=='bound'||p.sessionId!==b.id||!live(a))throw Error('blocked')
    if(method.startsWith('session/')){
      if('card' in p||'epoch' in p)throw Error('blocked')
      return server.handleRequest(method,p)
    }
    if(!card(p))throw Error('blocked')
    if(method==='local/select'){
      a.model.select({provider:'P',model:'B'})
      return a.model.current()
    }
    if(method==='local/compact'){
      if(!command||c.commands.find(a,'compact')!==command)throw Error('unavailable')
      const execution=await c.commands.execute(a,'/compact',[],new AbortController().signal)
      assert.equal(a.inbox.hasPending,false)
      return execution.result
    }
    if(method==='local/steer'){
      assert.equal(a.status,'running')
      const message=createUserMessage({content:[{type:'text',text:'hint'}],source:{kind:'user'}})
      a.steer(message)
      assert.equal(a.inbox.nextStep[0].id,message.id)
      return a.inbox.nextStep.length
    }
    if(method==='local/stop'){
      a.cancel({kind:'user'},{keepInbox:true})
      await a.whenIdle()
      return {status:a.status,remaining:a.inbox.nextStep.length}
    }
    throw Error('blocked')
  })
  c.effect(()=>{
    wire.start()
    return async()=>{await server.shutdown();wire.close()}
  })
}
