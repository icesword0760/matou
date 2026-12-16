'use strict'
const fs=require('node:fs'), crypto=require('node:crypto'), assert=require('node:assert/strict')
const files={}
for(const row of fs.readFileSync(__dirname+'/reviewed.sha256','utf8').trim().split('\n')){
 const [hash,path]=row.split('  '), file=process.argv[2]+'/'+path
 const data=fs.readFileSync(file)
 assert.equal(crypto.createHash('sha256').update(data).digest('hex'),hash)
 const pkg=path.split('/')[0]
 assert.equal(JSON.parse(fs.readFileSync(process.argv[2]+'/'+pkg+'/package.json')).version,'0.2.2-rc.1')
 files[path.includes('builtin')?'builtin':pkg.slice(4)]=data.toString().split('\n')
}
function cut(file,...ranges){
 return ranges.map(([a,b])=>files[file].slice(a-1,b).join('\n')).join('\n')
}
// Exact hash-checked methods only. No module entry points. All dependencies below are local doubles.
const src=[
 cut('builtin',[1,38]).replace(/^export /gm,''),
 cut('scope',[15,83]),'class Layers {',cut('scope',[177,181]),'}',
 cut('commands',[78,95],[102,204],[440,476]),'class Registry {',
 cut('commands',[266,269],[287,298],[327,425]),'}',
 cut('sdk-jsonrpc-server',[239,250],[260,289],[297,305]),'class SDK {',
 cut('sdk-jsonrpc-server',[504,518],[525,575],[583,597],[713,745],[755,791]),'}',
 cut('agent',[102,126],[181,204]),cut('acp',[305,483]),
 cut('permission-presets',[51,53]),'class Presets {',cut('permission-presets',[300,311]),'}',
 cut('command-goal',[19,35]),
 'return {BUILTINS,resolveCommand,queryCommand,parseGoalCommand,Registry,Layers,CommandLayer,SDK,AgentModel,AcpModelControl,Presets}'
].join('\n')
const id=x=>x
const doubles={CommandId:id,SessionSeq:id,brandString:id,ReasoningEffortId:id,
 createUserMessage:x=>({...x,id:'m'}),durablePromptContent:(_,blocks)=>blocks,
 QueryActivity:class {accept(){} close(){}},AttachmentError:class extends Error{},
 admitEncodedImages:(store,images)=>images.map(()=>({id:++store.writes}))}
const {BUILTINS,resolveCommand,queryCommand,parseGoalCommand,Registry,Layers,CommandLayer,SDK,AgentModel,AcpModelControl,Presets}=Function(...Object.keys(doubles),'"use strict";\n'+src)(...Object.values(doubles))
const log=x=>console.log(JSON.stringify(x))
async function test(route,line,mode,expected){
 const events=[], queue=[], store={writes:0},agent={session:{append:(type,d)=>events.push([type,d])},followup:m=>queue.push(m)}
 const global=new CommandLayer(),local=new CommandLayer(agent)
 let layer=global, calls=0,done=0,steer=0,source=null,finish
 const reg=Object.assign(new Registry(),{ctx:{get:()=>mode==='noStore'?undefined:store},instanceToken:'fixture',commandSeq:0,
 layers:Object.assign(new Layers(),{global,chainLayers:()=>[local],effect:(_,fn)=>fn(layer)})})
 // Synthetic business outcomes, never official business handlers.
 const add=(name,definitionId,origin)=>reg.register({name,definitionId,description:'fixture',
 input:['goal','plan'].includes(name)?{hint:'fixture',attachments:true}:undefined,
 handler:({rawInput,attachments})=>{
 calls++;source=origin
 const arg=rawInput.trim()
 if(mode==='throw')throw Error('fixture')
 if(mode==='timeout')return new Promise(resolve=>{finish=()=>{done++;resolve({kind:'success'})}})
 if(name==='compact'&&arg || name==='permission'&&arg&&arg!=='read-only'||name==='goal'&&parseGoalCommand(arg).kind==='invalid-edit'||name==='plan'&&arg==='off'&&attachments.length)return {kind:'error',text:'rejected'}
 if(name==='plan'&&(arg&&arg!=='off'||attachments.length))steer++
 if(mode!=='empty'&&(name!=='permission'||arg))done++
 return {kind:'success'}
 }})
 const remove=Object.fromEntries(['permission','plan','goal','compact'].map(n=>[n,add(n,BUILTINS[n],'base')]))
 const saved=reg.find(agent,'compact')
 assert.throws(()=>add('compact','other','duplicate'),/already registered/)
 layer=local
 if(mode==='removed')remove.compact()
 if(['shadow','undo','clone'].includes(mode)){
 const undo=add('compact',mode==='clone'?BUILTINS.compact:'plugin','local')
 if(mode==='undo'){undo();undo()}
 }
 const pic=['image','noStore'].includes(mode)
 const blocks=[{type:'text',text:line}]
 if(pic)blocks.push({type:'image',mimeType:'image/png',data:'AA=='})
 const sdk=Object.assign(new SDK(),{initialized:true,ctx:{get:()=>mode==='absent'?undefined:reg},
 getOrCreateSession:async()=>({handle:{agent}}),assertLiveAgent(){},lifetime:new AbortController(),
 queryActivities:new Set(),commandTasks:new Set(),queryInvocation:{run:(_,fn)=>{if(mode==='lateRemove')remove.compact();return fn()}}})
 const params={sessionId:'s',contentBlocks:blocks}
 if(mode==='flag')params.commandOnly=true
 const candidate=queryCommand(line,reg.list(agent))
 let outcome,late
 try{
 if(route==='guard'&&reg.find(agent,'compact')!==saved)outcome='blocked'
 else if(route==='execute'||route==='guard'){
 const pending=reg.execute(agent,line,pic?[blocks[1]]:[],sdk.lifetime.signal)
 if(mode==='timeout'){
 // Deterministic caller deadline before the deferred handler settles.
 assert(finish);late={atDeadline:{done,events:events.length,prompt:queue.length}}
 outcome='unknown';finish();late.result=(await pending).result.kind
 }else outcome=(await pending)?.result.kind??'miss'
 }else{
 const r=await sdk.handleRequest('session/'+route,params)
 outcome=r.execution?.result.kind??(r.messageId?'prompt':r.kind)
 }
 }catch(err){if(!/fixture|selected command is unavailable|requires only/.test(err.message))throw err;outcome='thrown'}
 const observed=[outcome,calls,done,queue.length,steer]
 log({route,line,mode,candidate:candidate??null,matched:events.length>0,source,events:events.map(([t,d])=>[t,d.kind??d.name]),writes:store.writes,expected,observed,late})
 assert.deepEqual(observed,expected)
 if(events.length){assert.equal(events.length,2);assert.equal(events[0][1].commandId,events[1][1].commandId)}
}
async function main(){
 const prompt=['prompt',0,0,1,0], ok=['success',1,1,0,0], miss=['miss',0,0,0,0], reject=['error',1,0,0,0], zero=['success',1,0,0,0]
 for(const [line,mode,result] of [
 ['/compact','ok',ok],['/compact','empty',zero],['/compact extra','ok',prompt],['/permission','ok',prompt],['/permission read-only','ok',ok],['/permission bad','ok',reject],['/model','ok',prompt],['/missing','ok',prompt],['/压缩','ok',ok],['/权限 read-only','ok',ok],['/plan','ok',ok],['/plan on','ok',[...ok.slice(0,4),1]],['/plan off','image',reject],['/goal','ok',ok],['/goal edit','ok',reject],['/goal abc','image',ok],['/goal abc','noStore',['error',0,0,0,0]],['/compact','image',['error',0,0,0,0]],['/compact','absent',prompt],['/compact','shadow',prompt],['/compact','removed',prompt],['/compact','undo',ok],['/compact','clone',ok],['/compact','lateRemove',['thrown',0,0,0,0]],['/compact','throw',['thrown',1,0,0,0]],['/compact','flag',['thrown',0,0,0,0]]])await test('query',line,mode,result)
 await test('prompt','/compact','ok',prompt)
 for(const [line,mode,result] of [['/compact','ok',ok],['/compact extra','ok',reject],['/permission','ok',zero],['/压缩','ok',miss],['/model','ok',miss],['/compact','removed',miss],['/compact','shadow',ok],['/compact','timeout',['unknown',1,1,0,0]]])await test('execute',line,mode,result)
 for(const m of ['shadow','removed','clone'])await test('guard','/compact',m,['blocked',0,0,0,0])
 for(const arg of ['','pause','edit','edit abc','status','pause now'])log({arg,parsed:parseGoalCommand(arg)})
 await models()
}
function memoryModel(previous,options){
 const state={pending:null,lastUsed:previous},events=[]
 const model=new AgentModel(()=>state,{append:(t,d)=>{assert.equal(t,'model/selection');events.push(d);state.pending=d}},options)
 return {model,events}
}
async function models(){
 const previous={provider:'p',model:'terminal',reasoningEffort:'high'}
 for(const [modelName,effort,want] of [['terminal',undefined,'high'],['terminal','low','low'],['fixed',undefined,undefined]]){
 const {model,events}=memoryModel(previous,{})
 const sdk=Object.assign(new SDK(),{initialized:true,provider:'p',model:modelName,reasoningEffort:effort,scheduledSessions:new Map(),sessions:new Map(),sessionCreations:new Map(),
 ctx:{agents:{resume:async o=>{assert.equal(o.resumeSessionId,'s');o.setup(null,{model});return {agent:{model}}}}}})
 const reply=await sdk.resume({sessionId:'s'})
 assert.equal(model.current().reasoningEffort,want);assert.equal(model.current().model,modelName)
 assert.equal(events.length,modelName==='terminal'&&!effort?0:1)
 await assert.rejects(sdk.resume({sessionId:'s'}),/already open/)
 log({route:'sdkResume',id:'s',previous,modelName,effort,events,current:model.current(),reply,duplicate:'rejected'})
 }
 const {model,events}=memoryModel(previous,{provider:'p',model:'fixed'})
 let down=false
 const acp=new AcpModelControl({listProviders:()=>[{id:'p',name:'P'}],listModels:()=>['terminal','other'].map(id=>({id,name:id})),
 resolveCallConfig:s=>{if(down)throw Error('fixture offline');return s},
 resolveModelInfo:(_,m)=>({reasoning:{efforts:(m==='terminal'?['high','low']:['low']).map(id=>({id,name:id}))}})},model)
 const show=(stage,opts)=>log({stage,options:opts.map(o=>[o.id,o.currentValue]),current:model.current(),writes:events.length})
 const initial=await acp.options();show('acpInitial',initial)
 assert.equal(initial[1].currentValue,'high')
 const choice=initial[0].options[0].options[1].value
 const changed=await acp.set('model',choice);show('acpChange',changed)
 assert.equal(changed[1].currentValue,'')
 await assert.rejects(acp.set('reasoning_effort','high'),/unknown reasoning/)
 await assert.rejects(acp.set('model','bad'),/unknown model/)
 await assert.rejects(acp.set('permission','read-only'),/unknown session config/)
 assert.equal(events.length,1);show('rejected high, bad model, permission',await acp.options())
 const low=await acp.set('reasoning_effort','low');show('acpLow',low);assert.equal(low[1].currentValue,'low')
 down=true;const stale=await acp.options();show('acpUnresolved',stale);assert.equal(stale.length,1)
 const presets={'read-only':{sandbox:'read-only',approval:'ask'},'workspace-write':{sandbox:'workspace-write',approval:'ask'}}
 const p=Object.assign(new Presets(),{presets,specOf:n=>presets[n],ctx:{shell:{sandboxMode:'workspace-write'},approval:{config:{policy:'ask'}}}})
 for(const [sandbox,approval,want] of [['read-only','ask','read-only'],[null,'ask','workspace-write'],['read-only','never','custom']]){
 const state={preset:'read-only',sandbox,approval},derived=p.derive(state)
 assert.equal(derived,want);log({state,derived})
 }
}
main().then(()=>log({result:'PASS'})).catch(e=>{console.error(e);process.exitCode=1})
