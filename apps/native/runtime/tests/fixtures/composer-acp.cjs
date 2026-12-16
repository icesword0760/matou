
const [log, mode] = process.argv.slice(1);
let answers=0, held, resumedMode='default';
const model = {id:'model', category:'model', type:'select', name:'Model',
  currentValue:'a', options:[{value:'a', name:'A'}, {value:'b', name:'B'}]};
const options = [model,{...model,id:'permissions',category:'mode'},{...model,id:'thought_level',category:'thought_level'}];
const send = x => console.log(JSON.stringify({jsonrpc:'2.0',...x}));
const update = u => send({method:'session/update',params:{sessionId:'s',update:u}});
require('readline').createInterface({input:process.stdin}).on('line', line => {
 const {id,method} = JSON.parse(line);
 if(log.endsWith('.counts')) {
   if(!method && id==='req_permission') {
     const denied=JSON.parse(line).result?.outcome?.optionId==='no';
     require('fs').appendFileSync(log,denied?'deny\n':'wrong\n');
     return send({id:held,result:{stopReason:'end_turn'}});
   }
   const kind = method==='session/prompt' ? (line.includes('"gamma"')?'body3':'wrong') : method;
   require('fs').appendFileSync(log,kind+'\n');
 }
 if(mode.startsWith('choice-image-')) {
   const name = mode === 'choice-image-alias' ? 'other' : 'gemini-3.1-pro';
   model.currentValue = model.options[0].value = name;
   if(method === 'initialize') return send({id, result:{
     protocolVersion:1,agentInfo:{name:'Antigravity ACP Server',version:'1.5.27'},
     agentCapabilities:{promptCapabilities:{image:true}},
     authMethods:[{id:'gemini-api-key',name:'API key'}]
   }});
   if(method === 'authenticate') {
     const params = JSON.parse(line).params;
     require('fs').appendFileSync(log, Object.keys(params).length===1 && params.methodId==='gemini-api-key'?'method\n':'unexpected\n');
     if(mode==='choice-image-denied') return send({id,error:{code:-32000,message:'Authentication required'}});
     return send({id,result:{}});
   }
 }
 if(method==='initialize') return send({id,result:{protocolVersion:1,agentCapabilities:{loadSession:true,...(mode.startsWith('image-')?{promptCapabilities:{image:mode!=='image-off'}}:{})}}});
 if(mode.startsWith('choice-')) {
   const selection=JSON.parse(line).params;
   const base={...model,id:'thought_level',name:'Thinking',category:'thought_level',currentValue:'low',
     options:['low','high'].map(value=>({value,name:value}))};
   const modes=['default','plan'].map(id=>({id,name:id}));
   const policy={...model,id:'mode',name:'Mode',category:'mode',currentValue:'default',
     options:modes.map(({id})=>({value:id,name:id}))};
   const controls=()=>({configOptions:[model,base,policy]});
   const commands=()=>update({sessionUpdate:'available_commands_update',availableCommands:[{name:'help',description:'Help'}]});
   if(method==='session/new'){
     send({id,result:{sessionId:'s',modes:{currentModeId:'default',availableModes:modes},...controls()}});
     commands();return update({sessionUpdate:'fixture_barrier'});
   }
   if(method!=='session/set_config_option')return;
   require('fs').appendFileSync(log,line+'\n');
   if(selection.configId==='thought_level'){
     base.currentValue=selection.value;
     if(mode==='choice-model-drift')model.currentValue='b';
   }else if(selection.configId==='model'){
     model.currentValue=selection.value;
     base.currentValue='low';
     base.options=[{value:'low',name:'Low'}];
   }else return;
   if(mode==='choice-mode-drift')policy.currentValue='accept-edits';
   const announce=()=>update({sessionUpdate:'config_option_update',...controls()});
   if(mode==='choice-before')announce();
   send({id,result:controls()});
   if(mode==='choice-revocation')model.currentValue='b';
   if(mode!=='choice-before')announce();
   commands();return update({sessionUpdate:'finished'});
 }
 if(mode.startsWith('permission-')) {
   const target=JSON.parse(line).params?.value || (mode.startsWith('permission-plan')?'plan':'default');
   const values=mode.startsWith('permission-plan-only')?['plan']:['default','plan','accept-edits'].filter(v=>mode!=='permission-single'||v!=='plan');
   const configOptions=[model,options[2],{id:'mode',category:'mode',name:'Mode',type:'select',currentValue:target,
     options:values.map(value=>({value,name:value}))}];
   if(method==='session/new'||method==='session/load') {
     if(mode==='permission-load-model') model.currentValue='b';
     if(mode==='permission-load-effort') options[2].currentValue='b';
     if(mode==='permission-load-retired') {
       model.currentValue='b'; model.options=model.options.slice(1);
     }
     if(['permission-load-both','permission-load-drift'].includes(mode)) {
       model.currentValue='b'; options[2].currentValue='b';
       options[2].options=options[2].options.slice(1);
     }
     if(mode==='permission-no-model') configOptions.shift();
     if(mode==='permission-before') update({sessionUpdate:'current_mode_update',currentModeId:'accept-edits'});
     send({id,result:{sessionId:'s',configOptions,modes:{currentModeId:target,
       availableModes:values.map(id=>({id,name:id}))}}});
     if(mode==='permission-commands') update({sessionUpdate:'available_commands_update',availableCommands:[{name:'help',description:'Help'}]});
     if(mode==='permission-stale') update({sessionUpdate:'current_mode_update',currentModeId:'accept-edits'});
     return update({sessionUpdate:'fixture_barrier'});
   }
   require('fs').appendFileSync(log,line+'\n');
   if(method!=='session/set_config_option') return;
   if(mode.startsWith('permission-load-')) {
     const {configId}=JSON.parse(line).params;
     if(configId==='mode') resumedMode=target;
     else {
       if(configId==='model') {
         model.currentValue=target;
         options[2].options=model.options;
       } else if(configId==='thought_level') options[2].currentValue=target;
       configOptions[2].currentValue=mode==='permission-load-drift'?'default':resumedMode;
       if(mode==='permission-load-both') {
         send({id,result:{configOptions}});
         const snapshot=JSON.parse(JSON.stringify(configOptions));
         return setTimeout(()=>update({sessionUpdate:'config_option_update',configOptions:snapshot}),30);
       }
       update({sessionUpdate:'config_option_update',configOptions});
       return send({id,result:{configOptions}});
     }
   }
   if(JSON.parse(line).params.configId==='model') {
     model.currentValue=target;
     configOptions[2].currentValue=mode==='permission-drift'?'accept-edits':'default';
     if(mode==='permission-plan-only-same') configOptions[2].currentValue='plan';
     if(mode==='permission-plan-only-removed') configOptions.pop();
     return send({id,result:{configOptions}});
   }
   if(mode==='permission-effort') options[2].currentValue='b';
   if(mode==='permission-model-drift') model.currentValue='b';
   const reply=()=>send({id,result:{configOptions:mode==='permission-model'?[model]:configOptions,
     ...(mode==='permission-wrong-session'?{sessionId:'other'}:{}),
     ...(mode==='permission-conflict'?{modes:{currentModeId:'default'}}:{})}});
   if(mode==='permission-early') reply();
   if(mode==='permission-approval') send({method:'session/request_permission',id:99,params:{
     sessionId:'s',toolCall:{toolCallId:'t',title:'Action'},options:[{optionId:'no',kind:'reject_once',name:'Deny'}]}});
   const change={sessionUpdate:'current_mode_update',currentModeId:target};
   if(mode==='permission-foreign') send({method:'session/update',params:{sessionId:'other',update:change}});
   else update(change);
   if(mode!=='permission-missing') update({sessionUpdate:'config_option_update',configOptions});
   if(mode!=='permission-early') reply();
   if(mode==='permission-commands' && target==='default') update({sessionUpdate:'available_commands_update',availableCommands:[]});
   if(mode==='permission-revoke') update({...change,currentModeId:'accept-edits'});
   return;
 }
 if(method==='session/load' && mode==='restore') return send({id,result:{
   sessionId:'s',modes:{currentModeId:'plan',availableModes:[{id:'plan',name:'Plan'}]},
   configOptions:[model,{...model,id:'mode',category:'mode',currentValue:'plan',options:[{value:'plan',name:'Plan'}]},
     {...model,id:'thought_level',category:'thought_level',currentValue:'high',options:[{value:'high',name:'High'}]}]
 }});
 if(method==='session/load') return send({id,result:{sessionId:'s',configOptions:options}});
 if(method==='session/new') {
   if(mode==='duplicate') options.push(model);
   if(mode==='duplicate-value') model.options.push({name:'C',value:'b'});
   if(mode==='broken') options.push({id:'model'});
   if(mode==='ambiguous') model.options[1].name='A';
   if(mode==='unknown') model.id='unknown';
   send({id,result:{sessionId:'s',configOptions:options}});
   if(mode==='foreign') send({method:'session/update',params:{sessionId:'old',update:{sessionUpdate:'current_mode_update'}}});
   if(mode==='backlog') {
     for(let i=0;i<128;i++) update({sessionUpdate:'filler'});
     update({sessionUpdate:'config_option_update',configOptions:[]});
   }
   if(mode==='refresh') update({sessionUpdate:'config_option_update',configOptions:options});
   if(mode==='pending'||mode==='image-pending') send({method:'session/request_permission',id:99,params:{
     sessionId:'s',toolCall:{toolCallId:'t',title:'Action'},
     options:[{optionId:'yes',kind:'allow_once',name:'Allow'}]}});
   if(mode==='replace') {
     send({method:'session/update',params:{sessionId:'foreign',update:{sessionUpdate:'available_commands_update',
       availableCommands:[{name:'private',description:'not this session'}]}}});
   }
   if(mode==='commands'||mode==='replace') {
     const list = names=>update({sessionUpdate:'available_commands_update',
         availableCommands:names?.map(name=>({name,description:name}))});
     list(['old']); list(['new']); if(mode==='commands') list(null);
   }
   update({sessionUpdate:'fixture_barrier'});
   return;
 }
 if(!log.endsWith('.counts')) require('fs').appendFileSync(log,line+'\n');
 if(method==='session/cancel' && held) return send({id:held,result:{stopReason:'cancelled'}});
 if(method==='session/prompt' && mode.startsWith('usage-')) {
   const context = {sessionUpdate:'usage_update',used:53000,size:200000};
   const reply = text => update({sessionUpdate:'agent_message_chunk',content:{type:'text',text}});
   reply('a');
   if(mode!=='usage-none') {
     update(context);
     update(context);
   }
   send({method:'session/update',params:{sessionId:'old',update:{...context,used:1}}});
   reply('b');
   send({id,result:{stopReason:'end_turn',...(mode==='usage-final'?
     {usage:{inputTokens:120,outputTokens:7,totalTokens:127}}:{})}});
   reply('background');
   update({...context,used:2});
   return;
 }
 if(method==='session/prompt' && mode==='replace') {
   update({sessionUpdate:'available_commands_update',availableCommands:[]});
   if(log.endsWith('.counts')) {
     held=id;
     return send({method:'session/request_permission',id:'req_permission',params:{
       sessionId:'s',toolCall:{toolCallId:'t',title:'Action'},
       options:[{optionId:'no',kind:'reject_once',name:'Deny'}]}});
   }
   return send({id,result:{stopReason:'end_turn'}});
 }
 if(method==='session/prompt' && mode==='image-out-of-order') {
   held=id;
   send({id:99999,result:{stopReason:'end_turn'}});
   return update({sessionUpdate:'finished'});
 }
 if(method==='session/prompt' && mode==='image-approval') {
   held=id;
   return send({method:'session/request_permission',id:99,params:{
     sessionId:'s',toolCall:{toolCallId:'t',title:'Action'},
     options:[{optionId:'yes',kind:'allow_once',name:'Allow'}]}});
 }
 if(mode==='image-approval' && !method && id===99 && held)
   return send({id:held,result:{stopReason:'end_turn'}});
 if(method==='session/prompt' && mode==='image-refuse') return send({id,result:{stopReason:'refusal'}});
 if(method==='session/prompt' && mode==='image-hold') {held=id; return;}
 if(method==='session/prompt' && mode==='image-disconnect') return process.exit(0);
 if(method==='session/prompt' && mode==='image-late-foreign')
   return setTimeout(()=>send({id,result:{sessionId:'other',stopReason:'end_turn'}}),2500);
 if(method==='session/prompt' && mode==='image-other') return send({id,result:{sessionId:'other',stopReason:'end_turn'}});
 if(method==='session/prompt' && mode==='image-error') return send({id,error:{code:-32603,message:'unknown'}});
 if(method==='session/prompt') return send({id,result:{stopReason:'end_turn'}});
 if(mode.startsWith('catalog-')||mode.startsWith('config-reject')) {
   const refresh=()=>mode.startsWith('config-') ? update({sessionUpdate:'config_option_update',configOptions:[]}) : update({sessionUpdate:'available_commands_update',availableCommands:[]});
   if(mode.endsWith('first')) refresh();
   if(mode.includes('reject')) send({id,error:{code:-32602,message:'rejected'}});
   else {model.currentValue='b';send({id,result:{configOptions:options}});}
   if(mode.endsWith('last')) refresh();
   return update({sessionUpdate:'finished'});
 }
 if(mode==='hold') return;
 if(mode==='late') return setTimeout(()=>{
   model.currentValue='b';
   send({id,result:{configOptions:options}});
 },3500);
 if(mode==='bad-session') {
   send({id,result:{sessionId:'other',configOptions:options}});
   return update({sessionUpdate:'finished'});
 }
 if(mode==='answers') {
   if(method==='session/set_config_option') {
     send({method:'session/request_permission',id:91,params:{
       sessionId:'s',toolCall:{toolCallId:'t',title:'Action'},
       options:[{optionId:'yes',kind:'allow_once',name:'Allow'}]}});
     send({method:'elicitation/create',id:92,params:{mode:'form',sessionId:'s',message:'Notes',
       requestedSchema:{type:'object',required:['note'],properties:{note:{type:'string'}}}}});
   } else if(!method && ++answers===2) update({sessionUpdate:'finished'});
   return;
 }
 if(mode==='eof') return process.exit(0);
 if(mode==='before') update({sessionUpdate:'config_option_update',configOptions:[]});
 if(mode==='reject') return send({id,error:{code:-32602,message:'rejected'}});
 if(mode!=='wrong') model.currentValue='b';
 send({id,result:{configOptions:options}});
 if(mode==='after') update({sessionUpdate:'config_option_update',configOptions:[]});
 update({sessionUpdate:'finished'});
});
