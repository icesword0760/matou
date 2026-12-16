import {createRequire} from 'node:module'
import assert from 'node:assert/strict'
const require = createRequire(process.argv[2]+'/package.json')
const load = name => require('@deepseek-ai/dsh-'+name)
const {CommandRuntime}=load('commands')
const compact=load('command-compact')
const {BasicCompactionEngine}=load('compaction-basic')
const {Session}=load('session')
const {createUserMessage}=load('llm')
const {HarnessSdkJsonRpcServer}=load('sdk-jsonrpc-server')
const ctx=new (require("@deepseek-ai/cordis").Context)()
const commands=new CommandRuntime(ctx)
import {readFileSync} from 'node:fs'
const version = name => JSON.parse(readFileSync(process.argv[2]+'/'+name+'package.json')).version
const release='0.2.2-rc.1'
assert.equal(version(''),release)
for(const k of ['commands','command-compact','scope','compaction','compaction-basic','session','llm','sdk-jsonrpc-server','sdk-protocol','attachment']){
  assert.equal(version('node_modules/@deepseek-ai/dsh-'+k+'/'),release)
}
console.log('DSH',release,'Node',process.version,'Cordis',version('node_modules/@deepseek-ai/cordis/'))
assert.equal(process.permission.has('fs.write'),false)
assert.equal(process.permission.has('child'),false)
assert.equal(process.permission.has('fs.read',process.env.HOME),false)
const session=new Session('R')
const events=(from=0)=>Array.from({length:session.seq-from},(_,i)=>session.eventAt(from+i))
const append=text=>session.append('user/message',createUserMessage({
  content:[{type:'text',text}],source:{kind:'user'}
}),{surfaceOp:'append'})
let pause
let mode, calls=0, maintenance=0, flushed=0, saved=[], replaced=0
const queue=[]
const agent={
  id:'R',session,status:'idle',options:{provider:'P',model:'A'},
  model:{current:()=>undefined,select(){}},
  followup:m=>queue.push(m.content[0].text),
  runMaintenance(fn){
    assert.equal(this,agent)
    maintenance++
    if(mode==='busy')throw Error('busy')
    return fn(new AbortController().signal)
  }
}
ctx.provide('agents',{
  get:id=>id==='R'?agent:undefined,roots:()=>[agent],list:()=>[agent],
  resume(o){assert.equal(o.resumeSessionId,'R');o.setup(ctx,agent);return {agent,dispose(){}}}
})
ctx.provide('tokenMeter',{
  measure:s=>({nodes:s.surface.nodes.map(seq=>({seq,tokens:500,heuristicTokens:500}))}),
  estimateMessage:()=>50
})
ctx.provide('llm',{
  listProviders:()=>[{id:'P'}],resolveCallConfig(){},
  async *stream(o){
    assert.equal(o.sessionId,'R')
    assert.equal(o.purpose,'compaction')
    assert.equal(o.messages.length,2)
    calls++
    if(pause){
      pause.enter.resolve()
      await pause.resume.promise
    }
    if(mode!=='blank')yield {type:'text-delta',index:0,text:'synthetic summary'}
    yield {type:'finish',reason:{kind:'stop'}}
  }
})
ctx.provide('sessions',{async flush(s){
  assert.equal(s,session)
  flushed++
  if(mode==='save-fail')throw Error('memory checkpoint unavailable')
  saved=structuredClone(events())
  if(mode==="lost-ack")client.close()
}})
new BasicCompactionEngine(ctx,{auto:false})
assert.equal(commands.find(agent,'compact'),undefined)
const plugin=await ctx.plugin(compact)
const find=()=>commands.find(agent,'compact')
let trusted=find()
assert.ok(trusted && Object.isFrozen(trusted))
assert.equal(ctx.commands.find(agent,'compact'),trusted)
const execute=(line='/compact',files=[])=>commands.execute(agent,line,files,new AbortController().signal)
const checked=(line='/compact',files=[])=>line==='/compact' && !files.length && trusted && find()===trusted
  ? execute() : undefined

async function test(name,operation,expected,pattern){
  mode=name
  const tail=session.surface.nodes.at(-1)
  const before=session.seq, counts=()=>[maintenance,calls,flushed,replaced,queue.length]
  const start=counts(), prior=saved
  const reply=await operation()
  const delta=counts().map((v,i)=>v-start[i])
  assert.deepEqual(delta,expected,name)
  const log=events(before)
  if(!reply){
    assert.equal(pattern,undefined)
    assert.equal(log.length,0)
    console.log(name,'blocked events=0 queue=0')
    return
  }
  assert.ok(pattern)
  const {commandId,result}=reply
  assert.ok(commandId)
  const [run,...rest]=log, done=rest.pop()
  assert.equal(run.type,'command/run')
  assert.equal(done.type,'command/done')
  assert.equal(run.data.commandId,commandId)
  assert.equal(done.data.commandId,commandId)
  assert.equal(done.data.kind,result.kind)
  assert.equal(done.data.text,result.text)
  assert.match(result.text,pattern)
  assert.equal(result.kind,['busy','blank','save-fail','attachment'].includes(name)?'error':'success')
  const summary=rest.find(e=>e.type==='compaction/summary')
  if(delta[1]){
    assert.deepEqual(rest.map(e=>e.type),name==='blank'
      ? ['compaction/start','compaction/end']
      : ['compaction/start','compaction/summary','user/message','compaction/end'])
    for(const e of rest.filter(e=>e.type.startsWith('compaction/'))){
      assert.ok(e.data.compactionId)
      assert.equal(e.data.compactionId,rest[0].data.compactionId)
      assert.equal(e.data.sourceCommandId,commandId)
    }
    assert.equal(!!rest.at(-1).data.error,name==='blank')
  }else assert.equal(rest.length,0)
  if(summary){
    const checkpoint=rest[2]
    assert.equal(summary.data.summary[0].text,'synthetic summary')
    assert.deepEqual(checkpoint.data.source,{kind:"compact-checkpoint",compactionId:summary.data.compactionId,sourceCommandId:commandId})
    assert.equal(checkpoint.surfaceOp.op,'replace')
    assert.deepEqual(checkpoint.sourceEventSeqs,[rest[0].seq,summary.seq,...summary.data.shadowedSeqs])
    assert.equal(session.surface.nodes[0],checkpoint.seq)
    assert.equal(session.surface.nodes.length,2)
    assert.equal(session.surface.nodes[1],tail)
  }
  const ref=result.kind==='success'?summary?.seq:undefined
  assert.equal(result.sourceEventSeq,ref)
  assert.equal(done.data.sourceEventSeq,ref)
  if(delta[2] && name!=='save-fail'){
    assert.deepEqual(saved,events().slice(0,-1))
    assert.equal(saved.at(-1).type,'compaction/end')
  }else assert.equal(saved,prior)
  const received=name==="lost-ack"?clientResult:reply
  console.log(name,received?.result.kind??'unknown','server='+JSON.stringify(result.text),
    'maintenance/model/flush/other/queue='+delta.join('/'),
    'run='+run.seq,'summary='+(summary?.seq??'-'),'ref='+(ref??'-'),
    'savedThrough='+(saved.at(-1)?.seq??'-'),'done='+done.seq)
}
const none=[0,0,0,0,0],attempt=[1,0,0,0,0],full=[1,1,1,0,0]
import {PassThrough} from 'node:stream'
const {JsonRpcLineTransport}=load('sdk-protocol')
const input=new PassThrough(), output=new PassThrough()
const host=new JsonRpcLineTransport(input,output),client=new JsonRpcLineTransport(output,input)
const server=new HarnessSdkJsonRpcServer(ctx,host)
let observed,clientResult
host.onRequest((method,params)=>{
  if(method!=='probe/checked')return server.handleRequest(method,params)
  assert.equal(params.sessionId,'R')
  observed=checked()
  return observed??{blocked:true}
})
host.start()
client.start()
const request=(method,params)=>client.request(method,params)
await request('initialize',{cwd:process.cwd(),provider:'P',model:'A'})
await request('session/resume',{sessionId:'R'})
const query=text=>request('session/query',{sessionId:'R',contentBlocks:[{type:'text',text}]})
const wire=()=>request('probe/checked',{sessionId:'R'})
await test('empty',wire,attempt,/No compactable/)
await test('trailing',()=>checked('/compact extra'),none)
const files=[{type:'file',receiptId:'synthetic'}]
await test('attachment',()=>execute('/compact',files),none,/does not accept/)
append('old '.repeat(500))
append('recent')
await test('busy',wire,attempt,/unavailable/)
await test('blank',wire,full,/useful summary/)
await test('success',wire,full,/Compacted 1 /)
await test('save-fail',wire,full,/could not be saved/)

const replacement={...trusted,handler:inv=>{
  assert.equal(inv.agent,agent)
  replaced++
  return {kind:'success',text:'other'}
}}
const scope=load('scope').createScope(ctx,agent)
const other=[0,0,0,1,0]
for(const recheck of [false,true]){
  const gate=Promise.withResolvers()
  assert.equal(find(),trusted)
  const pending=gate.promise.then(()=>recheck?checked():execute())
  const undo=scope.ctx.commands.register(replacement)
  assert.notEqual(find(),trusted)
  assert.equal(find().definitionId,trusted.definitionId)
  await test(recheck?'await-recheck':'await-stale',()=>{
    gate.resolve()
    return pending
  },recheck?none:other,recheck?undefined:/^other$/)
  await undo()
  assert.equal(find(),trusted)
}
await test('during-summary',async()=>{
  pause={enter:Promise.withResolvers(),resume:Promise.withResolvers()}
  const task=wire()
  await Promise.race([pause.enter.promise,task.then(()=>assert.fail('missing pause'))])
  const undo=scope.ctx.commands.register(replacement)
  assert.equal(find().handler,replacement.handler)
  pause.resume.resolve()
  const result=await task
  assert.equal(find().handler,replacement.handler)
  pause=undefined
  await undo()
  return result
},full,/Compacted 1 /)
await scope.dispose()
assert.equal(find(),trusted)
await test('query-live',async()=>(await query('/compact')).execution,full,/Compacted 1 /)
assert.equal((await query('/compact extra')).kind,'prompt')
assert.deepEqual(queue,['/compact extra'])
console.log('query trailing queue+1')
await plugin.dispose()
assert.equal(find(),undefined)
await test('withdrawn',checked,none)
assert.deepEqual(await wire(),{blocked:true})
await test('execute-miss',()=>execute(),none)
assert.equal((await query('/compact')).kind,'prompt')
assert.deepEqual(queue,['/compact extra','/compact'])
console.log('query withdrawn queue+1')
const unregister=commands.register(replacement)
assert.notEqual(find(),trusted)
assert.equal(find().definitionId,trusted.definitionId)
await test('same-id',checked,none)
await test('query-same-id',async()=>(await query('/compact')).execution,other,/^other$/)
await unregister()

// Staged receipt admission yields before invoking the captured handler.
ctx.provide('attachments',{})
let admitted=0,originalCalls=0
const off=commands.registerFileReceiptResolver((a,id)=>{
  assert.equal(a,agent)
  assert.equal(id,'synthetic')
  admitted++
  return {name:'synthetic.txt'}
})
const withFile={name:'sample',definitionId:'sample',description:'sample',
  input:{hint:'file',attachments:true},handler:inv=>{
    assert.equal(inv.agent,agent)
    assert.equal(inv.attachments.length,1)
    originalCalls++
    return {kind:'success',text:'original'}
  }}
const remove=commands.register(withFile)
await test('file-wait',async()=>{
  const pending=execute('/sample',files)
  assert.equal(admitted,1)
  assert.equal(originalCalls,0)
  remove()
  assert.equal(commands.find(agent,'sample'),undefined)
  const undo=commands.register({...withFile,handler:replacement.handler})
  assert.equal(commands.find(agent,'sample').handler,replacement.handler)
  const result=await pending
  assert.equal(originalCalls,1)
  undo()
  return result
},none,/^original$/)
off()

// Explicitly select a fresh installation only in the known-empty fixture.
assert.equal(find(),undefined)
const fresh=await ctx.plugin(compact)
assert.notEqual(find(),trusted)
await test('old-selection',checked,none)
trusted=find()
assert.ok(trusted)
await test('lost-ack',async()=>{
  observed=undefined
  await assert.rejects(wire().then(r=>{clientResult=r}),/JSON-RPC transport closed/)
  assert.ok(observed)
  assert.equal(clientResult,undefined)
  return observed
},full,/Compacted 1 /)
await host.flush()
host.close()
await fresh.dispose()
assert.equal(find(),undefined)
assert.deepEqual(queue,['/compact extra','/compact'])
console.log('PASS client closed at checkpoint; no retry; queue=2 query controls only')
