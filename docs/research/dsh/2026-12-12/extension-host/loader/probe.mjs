import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
import {readFileSync} from 'node:fs'
import {pathToFileURL} from 'node:url'
const [pkg,mode]=process.argv.slice(2)
const req=createRequire(pkg+'/package.json')
const {boot,loadOverlayPatches}=req('@deepseek-ai/dsh-app-boot')
const {provideCmdline}=req('@deepseek-ai/dsh-cmdline')
const profile=import.meta.dirname+'/profile.yml'
const patch=import.meta.dirname+'/replace.patch.yml'
const names=['session','session-projection','agent','agent-loop','user-questions','commands','command-compact','sdk-app','sdk-jsonrpc-server']
assert.deepEqual(JSON.parse(readFileSync(profile)).map(r=>r.name),names.map(n=>'@deepseek-ai/dsh-'+n))
assert.deepEqual(JSON.parse(readFileSync(patch)),[{id:'sdk-jsonrpc-server',disabled:true},{insert:[{id:'local',name:'./entry.mjs',inject:['sdkAppStartup','loader']}]}])
const layers=mode==='control'?[]:loadOverlayPatches('dsh',patch)
assert.equal(process.version,'v24.13.0')
assert.equal(req(pkg+'/package.json').version,'0.2.2-rc.1')
for(const n of [...names,'app-boot','cmdline','sdk-protocol','llm']){
  assert.equal(req(pkg+'/node_modules/@deepseek-ai/dsh-'+n+'/package.json').version,'0.2.2-rc.1')
}
assert.equal(req('@deepseek-ai/cordis/package.json').version,'4.1.0')
assert.equal(req(pkg+'/node_modules/@deepseek-ai/cordis-plugin-loader/package.json').version,'1.1.0')
const cwd=process.cwd()
const binding=Object.freeze({card:'X',epoch:2,id:'R',cwd,createdAt:1,store:Symbol('store')})
let header={id:'R',version:4,cwd,createdAt:1,isSeeded:false}
if(mode==='child')header.origin='subagent'
if(mode==='directory')header.cwd=cwd+'/other'
if(mode==='reused')header.createdAt=2
const selection={provider:'P',model:'A',reasoningEffort:'high'}
const events=[{seq:0,time:1,type:'model/selection',data:selection}]
const trace=[]
let created=0,disposed=0,observed,compact=0,prepared,answered=false
const storage={
  identity:binding.store,
  async create(){trace.push('CREATE');throw Error('unexpected-create')},
  async open(id,access){
    trace.push(access)
    assert.equal(id,'R')
    if(mode==='missing')throw Error('missing')
    const snapshot=structuredClone(header)
    return {id,access,header:snapshot,inheritedEventCount:0,
      read:async()=>({events:structuredClone(events)}),
      async append(batch){
        trace.push('append')
        assert.equal(access,'write')
        assert.equal(snapshot.origin,mode==='swap'?'subagent':undefined)
        assert.deepEqual(batch.map(e=>e.type),['session/end-seed'])
      },
      async close(){
        trace.push(access+'-close')
        // Change the fixture between two independent opens, with no second writer.
        if(mode==='swap'&&access==='read')header={...header,origin:'subagent'}
      }}
  }
}
const ctx=await boot('dsh',profile,layers,c=>{
  provideCmdline(c,{args:[],exit:()=>process.exit(2),ready:{onReady(){return ()=>{}}}})
  c.provide('fixtureBinding',binding)
  c.provide('sessionPersistence',storage)
  c.provide('workingDirectory',{})
  c.provide('systemPrompt',{variable(){}})
  c.provide('llm',{listProviders:()=>[{id:'P'}],resolveCallConfig:()=>({})})
  c.provide('tools',{resolve:({modelSelection,signal})=>new Promise((_,reject)=>{
    prepared=modelSelection.model
    signal.addEventListener('abort',()=>reject(signal.reason),{once:true})
  })})
  c.provide('compaction',{async compactNow(a){
    assert.equal(a,observed)
    compact++
    return null
  }})
  c.on('agent/disposed',()=>{disposed++},{global:true})
  c.on('agent/created',({agent,source})=>{
    created++
    assert.equal(source,'resume')
    assert.equal(agent.id,'R')
    observed=agent
    if(mode!=='valid')return
    setImmediate(async()=>{
      assert.equal(c.agents.get('R'),agent)
      assert.ok(c.agents.roots().includes(agent))
      assert.equal(await c.waterfall('schedule/resolve-agent','R',()=>{throw Error('no owner')}),agent)
      assert.deepEqual(agent.model.current(),selection)
      const questions=[{id:'q',question:'choose',options:[{label:'a'},{label:'b'}]}]
      const answer=await c.userQuestions.ask({agent,questions})
      assert.deepEqual(answer,{answers:[{id:'q',selected:['a']}]})
      assert.equal(await c.waterfall('approval/request',{agent,toolName:'test'},()=> 'next'),'allowed-once')
      answered=true
      console.error('same-agent answer=a approval=allowed-once')
    })
  },{global:true})
},pathToFileURL(pkg+'/package.json').href)
const control=mode==='control'
const entries=[...ctx.loader.entries()]
assert.equal(entries.length,control?10:11)
const sdk=ctx.loader.resolve('include:sdk-jsonrpc-server')
assert.equal(sdk.disabled,!control)
assert.equal(Boolean(sdk.fiber),control)
for(const e of entries)if(e!==sdk)assert.ok(e.fiber&&!e.disabled)
const owner=control?sdk:ctx.loader.resolve('include:local')
assert.equal(ctx.loader.locate(owner.fiber),'include:'+owner.options.id)
assert.equal(ctx.sdkSessionActivation.ready,true)
assert.equal(process.stdin.listenerCount('data'),1)
console.error('loader='+owner.options.id+' readers=1')
process.on('exit',code=>{
  assert.equal(code,0)
  assert.equal(process.stdin.listenerCount('data'),0)
  const ok=mode==='valid', opened=ok||mode==='swap'
  const expected=control||['card','wrong-id','stale'].includes(mode)?[]:mode==='missing'?['read']:['read','read-close']
  if(opened)expected.push('write','append','write-close')
  assert.deepEqual(trace,expected)
  assert.equal(created,Number(opened))
  assert.equal(disposed,created)
  assert.equal(answered,ok)
  assert.equal(compact,Number(ok))
  assert.equal(prepared,ok?'B':undefined)
  console.error('trace='+(trace.join('>')||'none')+' create=0 agents='+created+'/'+disposed+' readers=0')
})
