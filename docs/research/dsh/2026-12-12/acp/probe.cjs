const fs=require('node:fs'),vm=require('node:vm'),crypto=require('node:crypto')
function extract(name,hash,ranges){
 const s=fs.readFileSync(process.argv[2]+'/dsh-'+name+'/lib/index.js','utf8')
 if(crypto.createHash('sha256').update(s).digest('hex')!==hash)throw Error('version mismatch')
 return ranges.map(([a,b])=>s.split('\n').slice(a-1,b).join('\n')).join('\n')
}
const source=extract('agent','8673b5cfadfbb6e6ce0bcb341d0ea2877adc2986eab1c2b6c8baf32726534c92',[[102,126],[181,204]])+'\n'+extract('acp','5893cc3ae1972b5b5826d5847b72d67ed71b105af25ab9b2c50549af5ca0f214',[[17,170],[305,483],[605,1007],[1020,1036],[1047,1391]])
const cwd="/synthetic/project", log=(...x)=>console.log(JSON.stringify(x))
const {apply,AgentModel}=vm.runInNewContext(source+'\n;({apply,AgentModel})',{
 AbortController,ReasoningEffortId:String,brandString:String,createUserMessage:x=>({...x,id:'m'}),
 RequestError:class extends Error{static invalidParams(_,m){return new this(m)}static internalError(_,m){return new this(m)}},
 isAbsolute:p=>p.startsWith('/'),realpath:async p=>p,installModelSelection(){},mountAcpMcpServers(){},
 agent:()=>bridge, methods:{agent:{initialize:'init',authenticate:'auth',session:Object.fromEntries(['new','list','resume','close','setConfigOption','prompt','cancel'].map(x=>[x,x]))},client:{session:{requestPermission:'permission'}}}
},{codeGeneration:{strings:false,wasm:false}})
const hooks={},rpc={},bridge={onRequest(k,f){rpc[k]=f;return this},onNotification(k,f){return this.onRequest(k,f)},connect(){return {closed:new Promise(()=>{}),client:{notify(p,r){log("broken route",values(r.update))},request(k,p){log(k,p.options.map(x=>x.optionId));return {outcome:decision}}}}}}
let decision,gate,ready,fail=false,broken=false
const state={pending:null,lastUsed:{provider:'p',model:'saved',reasoningEffort:'high'}}
const sessionId='synthetic',header={id:sessionId,cwd},session={id:sessionId,header,append(type,v){log(type,v);state.pending=v}}
const a={session,id:'a',status:'idle',followup(m){log('followup',m.content);this.status='running';ready.resolve()},cancel(c){log('cancel',c)},whenIdle(){return gate.promise}}
const ctx={on(k,f){hooks[k]=f},effect(){},get(){},sessions:{get(){}},sessionPersistence:{stat:()=>({header})},
 agents:{get:()=>a,resume({resumeSessionId,agentOptions}){log('resume',resumeSessionId,agentOptions);a.model=new AgentModel(()=>state,session,agentOptions);return {agent:a}}},
 llm:{resolveCallConfig(s){if(broken)throw Error('route unavailable');return s},listProviders(){if(fail)throw Error('catalog failure');return [{id:'p'}]},listModels:()=>[{id:'saved'},{id:'other'}],resolveModelInfo:()=>({reasoning:{efforts:[{id:'high'},{id:'low'}]}})}}
apply(ctx,{stream:{},provider:'deepseek-official',model:'deepseek-v4-flash'})
const call=(key,p={})=>rpc[key]({params:{sessionId,cwd,...p}})
const values=r=>r.configOptions.map(x=>[x.id,x.currentValue])
async function main(){
 const service=vm.runInNewContext('({'+extract('user-questions','69fee77aa57cc43de583d53a4877394c4cf3b5d58b8d7579fd8095c0a015bfbd',[[539,543],[676,719]]).replace('async ask(request)',',async ask(request)')+'})',{
  UserQuestionError:class extends Error{constructor(m,c){super(m);this.code=c}},scopeTarget:x=>x,restoreUserQuestionError:x=>x
 })
 const child={id:'child'}
 service.ctx={get:()=>({get:id=>id==='a'?a:child,roots:()=>[a]}),waterfall:(_,k,r,next)=>hooks[k]?hooks[k](r,next):next()}
 for(const agent of [a,child])log('question',agent.id,await service.ask({agent,questions:[{id:'q',question:'A or B?',options:[{label:'A'},{label:'B'}]}]}).catch(e=>e.code))
 log('bindings',Object.keys(rpc),Object.keys(hooks))
 log('cwd mismatch',await call('resume',{cwd:cwd+'/other'}).catch(e=>e.message))
 log('restored',values(await call('resume')))
 const ask=(agent,callId)=>hooks['approval/request']({agent,callId},()=> 'next')
 for(decision of [{outcome:'selected',optionId:'allow-once'},{outcome:'selected',optionId:'reject-once'},{outcome:'cancelled'}])log('answer',await ask(a,'c'))
 log('child/noCall',await ask({session:{id:'child'}},'c'),await ask(a))
 for(const text of ['/compact','/compact extra','/plan','/goal status','/skill','/permission read-only']){
 gate=Promise.withResolvers();ready=Promise.withResolvers()
 const p=call('prompt',{prompt:[{type:'text',text}]})
 await Promise.race([ready.promise,p.then(()=>{throw Error('unexpected completion')})])
 if(text==='/compact') log('busy',await call('prompt',{prompt:[{type:'text',text:'more'}]}).catch(e=>e.message))
 await call('cancel');a.status='idle';gate.resolve();log('terminal',await p)
 }
 for(const [configId,value] of [['permission','readonly'],['model','["p","other"]'],['reasoning_effort','low']]){
 try{log('config',values(await call('setConfigOption',{configId,value})))}catch(e){log('error',e.message)}
 }
 fail=true
 await call('setConfigOption',{configId:'reasoning_effort',value:'high'}).catch(e=>log('after write',e.message,a.model.current()))
 fail=false;broken=true
 hooks['llm/adapters-updated']()
}
main().catch(e=>{console.error(e);process.exitCode=1})
