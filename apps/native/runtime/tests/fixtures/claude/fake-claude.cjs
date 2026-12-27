'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const readline = require('node:readline');
const frames = require('./protocol.json');
const lifecycle = require('./lifecycle.json');

const args = process.argv.slice(2);
const checkedPermission = process.env.MATOU_FIXTURE_SCENARIO?.startsWith('checked-permission-');
const planLaunch = checkedPermission && args[2] === '--permission-mode';
const flags = [
  ...(checkedPermission && args[0] === '--model' ? ['--model', 'fixture-model'] : []),
  ...(planLaunch ? ['--permission-mode', 'plan'] : []),
  '--input-format', 'stream-json', '--output-format', 'stream-json',
  '--verbose', '--print', '--include-partial-messages',
  '--permission-prompt-tool', 'stdio',
];
assert.ok(flags.every((value, index) => args[index] === value));
const [mode, sessionId] = args.slice(flags.length);
assert.equal(args.length, flags.length + 2);
assert.ok(['--session-id', '--resume'].includes(mode));
assert.match(sessionId, /^[a-f0-9-]{36}$/);
const scenario = process.env.MATOU_FIXTURE_SCENARIO;
const log = process.env.MATOU_FIXTURE_LOG;
assert.equal(process.env.ANTHROPIC_BASE_URL, 'https://fixture.invalid');
assert.equal(process.env.ANTHROPIC_AUTH_TOKEN, 'fixture-token');
assert.equal(process.env.ANTHROPIC_API_KEY, 'fixture-key');
assert.equal(fs.realpathSync(process.env.CLAUDE_CONFIG_DIR), fs.realpathSync(process.cwd()));
assert.equal(process.env.MATOU_FIXTURE_SETTING, 'fixture-setting');
assert.equal(process.env.CLAUDE_CODE_SDK_READS_SESSION_STATE, '1');

function record(value) {
  if (log.endsWith('.counts')) {
    const kind = value.type === 'user' ? (value.message.content === 'alpha' ? 'body0' : 'wrong') :
      value.request?.subtype ?? value.type ?? 'boot';
    return fs.appendFileSync(log, kind + '\n');
  }
  fs.appendFileSync(log, JSON.stringify(value) + '\n');
}
function emit(frame) {
  process.stdout.write(JSON.stringify(frame) + '\n');
}
function response(id, payload) {
  emit({type: 'control_response', session_id: scenario === 'checked-null' ? null : undefined,
    response: {subtype: 'success', request_id: id, response: payload}});
}
function system(id = sessionId) {
  emit({...frames.system, session_id: id});
}

record({args, cwd: process.cwd()});
let initialized = false;
let applied = 'first-id', effort = 'low';
let prompt;
const petal = {name:'petal77',description:'QA petal (project)',argumentHint:''};
let reloads = 0;
const mcpName = 'mcp__garden__petal';
const mcpDisplay = 'garden:petal (MCP)';
let mcpUser;
const suggestions = [
  {type: 'addRules', behavior: 'allow', rules: [{toolName: 'Bash'}], destination: 'session'},
  {type: 'addRules', behavior: 'allow', rules: [{toolName: 'Bash', ruleContent: 'fixture-command'}], destination: 'localSettings'},
];
function permission() {
  return {...frames.permission, request: {...frames.permission.request,
    permission_suggestions: suggestions,
    ...(prompt === 'edit' ? {supports_updated_input: true} : {}),
  }};
}
function toolResult(toolId, denied = false) {
  emit({type: 'user', session_id: sessionId, parent_tool_use_id: null,
    uuid: '66666666-6666-4666-8666-666666666666',
    message: {role: 'user', content: [{type: 'tool_result', tool_use_id: toolId, content: denied ? 'The user denied this request' : 'fixture', ...(denied ? {is_error: true} : {})}]}});
}
function rootResult() {
  emit({...frames.result, session_id: sessionId});
}
function taskFrame(key) {
  emit({...lifecycle[key], session_id: sessionId});
}
function assistant(uuid, id, text, parent = null) {
  emit({type: 'assistant', uuid, session_id: sessionId, parent_tool_use_id: parent,
    message: {role: 'assistant', id, content: [{type: 'text', text}]}});
}
let hookSequence = 0;
function hook(toolId, behavior) {
  emit({type: 'system', subtype: 'hook_response', session_id: sessionId,
    hook_id: 'hook-1', hook_name: 'PermissionRequest:Bash', hook_event: 'PermissionRequest',
    outcome: 'success', exit_code: 0, stdout: '', stderr: '',
    output: JSON.stringify({hookSpecificOutput: {hookEventName: 'PermissionRequest', decision: {behavior}}, tool_use_id: toolId}),
    uuid: `90000000-0000-4000-8000-${String(++hookSequence).padStart(12, '0')}`,
  });
}
function onLine(line) {
  const frame = JSON.parse(line);
  record(frame);
  if (!initialized) {
    initialized = true;
    assert.equal(typeof frame.request_id, 'string');
    assert.notEqual(frame.request_id, '');
    assert.deepEqual(frame, {...frames.initialize, request_id: frame.request_id});
    if (scenario === 'unknown-resume' && mode === '--resume') {
      emit({type:'result',subtype:'error_during_execution',is_error:true,session_id:sessionId});
      process.exit(1);
    }
    if (scenario === 'exit-before-init') process.exit(9);
    if (scenario === 'no-init') {
      system();
      response('unrelated-request', frames.initialized.response.response);
      return;
    }
    if (scenario === 'wrong-early-session') system(frames.system.session_id);
    if (mode === '--resume' && !['wrong-early-session','restore'].includes(scenario)) system();
    const catalog = frames.initialized.response.response;
    if (checkedPermission) Object.assign(catalog, {
      current_permission_mode: (planLaunch && scenario !== 'checked-permission-ignore') || scenario === 'checked-permission-repaired' ? 'plan' : 'default',
      account: {apiProvider:'managed', tokenSource:'project'},
    });
    if (scenario === 'restore') Object.assign(catalog, {
      current_permission_mode:'plan', account:{apiProvider:'managed',tokenSource:'project'}
    });
    if (scenario === 'checked-model-wire' || scenario === 'exit-after-init') catalog.current_permission_mode = 'plan';
    if (scenario?.startsWith('checked-')) {
      catalog.models = [{value: 'fixture-model'}, {value: 'review'}];
      catalog.commands = [{name: 'plugin:review'}, {name: 'review'}, {name: 'review'}];
      if (scenario.startsWith('checked-model-')) catalog.models = [
        {value:'default',resolvedModel:'first-id'}, {value:'first',resolvedModel:'first-id'},
        {value:'fixture-model',resolvedModel:'second-id'}];
      if (scenario.startsWith('checked-model-')) for (const item of catalog.models) {
        item.supportsEffort = true;
        item.supportedEffortLevels = item.resolvedModel==='first-id'?['low','high']:['low','medium'];
      }
      if (scenario === 'checked-duplicate') catalog.models.push({value: 'fixture-model'});
      if (scenario === 'checked-invalid') catalog.models.push({value: 'bad value'});
    }
    if (scenario?.startsWith('checked-prompt-')) Object.assign(catalog, {
      current_permission_mode:'default', hooks_applied:true, hook_on_failure_supported:true,
      claude_code_version:'2.1.337', commands:[{name:mcpDisplay,argumentHint:''}],
    });
    if (scenario?.startsWith('checked-plugins-')) Object.assign(catalog, {
      current_permission_mode:'default', hooks_applied:true, hook_on_failure_supported:true,
      claude_code_version:'2.1.337',
      commands:[{name:'reload-plugins',builtin:true,argumentHint:'[--force]'},
        ...scenario.endsWith('shadow') ? [{name:'other',aliases:['reload-plugins']}] : []],
    });
    if (scenario?.startsWith('checked-skill-')) Object.assign(catalog, {
      current_permission_mode:'default', hooks_applied:true, hook_on_failure_supported:true,
      claude_code_version:'2.1.337', commands:[petal],
    });
    if (scenario?.startsWith('checked-compact-')) Object.assign(catalog, {
      current_permission_mode:'default', hooks_applied:true,
      hook_on_failure_supported:scenario!=='checked-compact-no-guard',
      commands:[{name:'compact',builtin:scenario!=='checked-compact-shadow'}],
    });
    if (mode === '--resume' && ['checked-history', 'checked-live'].includes(scenario)) {
      emit({type: 'assistant', uuid: '77777777-7777-4777-8777-777777777777',
        session_id: sessionId, parent_tool_use_id: null, isReplay: scenario === 'checked-history',
        message: {role: 'assistant', id: 'msg_resume', content: [{type: 'text', text: 'fixture'}]}});
    }
    if (scenario === 'checked-early') {
      emit({...frames.question, session_id: frames.system.session_id});
      emit(frames.permission);
      emit({...frames.cancel, session_id: frames.system.session_id});
    }
    if (scenario === 'checked-early-cancel') {
      emit(frames.permission);
      emit(frames.cancel);
    }
    if (scenario === "checked-background") taskFrame("started");
    if (scenario === "checked-unknown") emit({type:"system", subtype:"session_state_changed", session_id:sessionId, state:"unknown"});
    if (scenario === 'checked-busy') {
      emit({type: 'system', subtype: 'session_state_changed', session_id: sessionId, state: 'requires_action'});
    }
    response(frame.request_id, catalog);
    if (scenario === 'checked-compact-revoked') {
      emit({type:'system',subtype:'commands_changed',session_id:sessionId,commands:[{name:'compact'}]});
      emit({type:'system',subtype:'commands_changed',session_id:sessionId,commands:catalog.commands});
    }
    if (scenario === 'checked-queued') emit(frames.permission);
    if (scenario === 'checked-pending') emit(frames.permission);
    if (scenario === 'checked-revoke') {
      emit({...frames.system, session_id: sessionId, slash_commands: [], skills: [], models: []});
      emit(frames.permission);
      emit(frames.cancel);
    }
    if (scenario === 'partial') process.stdout.write('{"type":');
    return;
  }

  if (scenario?.startsWith('checked-plugins-') && frame.request?.subtype === 'reload_plugins') {
    assert.deepStrictEqual(frame.request, {subtype:'reload_plugins',hold_on_cache_impact:true});
    if (scenario.endsWith('revoked'))
      emit({type:'system',subtype:'commands_changed',session_id:sessionId,commands:[]});
    response(frame.request_id,{plugins:[],commands:[{name:'new-entry'}],
      held:scenario.endsWith('held'),error_count:scenario.endsWith('partial')?1:0});
    return;
  }
  if (scenario?.startsWith('checked-prompt-')) {
    const input = {session_id:sessionId,cwd:process.cwd(),prompt:'/'+mcpName+' green',permission_mode:'default',prompt_id:'new'};
    if (frame.request?.subtype === 'mcp_status') {
      const changed = ++reloads === 3 && scenario.endsWith('-changed');
      response(frame.request_id,{mcpServers:[{name:'garden',source:'user',status:'connected',transport:'stdio',
        config:{type:'stdio',command:changed?'replaced':'original'}}]});
    } else if (frame.request?.subtype === 'reload_skills') {
      response(frame.request_id,{skills:scenario.endsWith('-shadow')?[{name:mcpName}]:[]});
    } else if (frame.type === 'user') {
      assert.equal(frame.message.content,input.prompt);
      mcpUser=frame.uuid;
      for (const state of ['queued','started']) emit({
        type:'command_lifecycle',session_id:sessionId,state,command_uuid:mcpUser
      });
      emit({type:'control_request',request_id:'first',request:{subtype:'hook_callback',
        callback_id:'matou-check-prompt',input:{...input,hook_event_name:'UserPromptSubmit'}}});
    } else if (frame.response?.request_id === 'first') {
      emit({type:'control_request',request_id:'expand',request:{subtype:'hook_callback',
        callback_id:'matou-check-expansion',input:{...input,hook_event_name:'UserPromptExpansion',
          expansion_type:'mcp_prompt',command_name:mcpName,command_args:'green',command_source:'mcp'}}});
    } else if (frame.response?.request_id === 'expand') {
      if (frame.response.response.decision === 'block') return;
      emit({type:'system',subtype:'init',session_id:sessionId,cwd:process.cwd(),
        mcp_servers:[{name:'garden',status:'connected'}],slash_commands:[mcpName]});
      const failure=scenario.endsWith('-failed');
      if (failure) emit({type:'assistant',session_id:sessionId,local_command_source:'untrusted error',
        local_command_run:{command:mcpDisplay,args:'green'},local_command_outcome:{kind:'failed'},
        message:{role:'assistant',content:[{type:'text',text:'private server error'}]}});
      else emit({type:'system',subtype:'status',session_id:sessionId,status:'requesting',
        user_message_uuids:[scenario.endsWith('-stale')?'old':mcpUser]});
      emit({type:'result',subtype:'success',num_turns:failure?0:1,is_error:false,session_id:sessionId});
    }
    return;
  }
  if (scenario?.startsWith('checked-skill-')) {
    const input = {session_id:sessionId,cwd:process.cwd(),prompt:'/petal77 qa_keep_226',permission_mode:'default',prompt_id:'current'};
    if (frame.request?.subtype === 'reload_skills') {
      reloads++;
      if (reloads === 2 && scenario === 'checked-skill-revoked')
        emit({type:'system',subtype:'commands_changed',session_id:sessionId,commands:[]});
      const skills = reloads === 2 && scenario === 'checked-skill-shadow' ? [petal,petal] : [petal];
      response(frame.request_id,{skills});
    } else if (frame.type === 'user') {
      assert.equal(frame.message.content,input.prompt);
      for (const state of ['queued','started']) emit({
        type:'command_lifecycle',session_id:sessionId,state,command_uuid:frame.uuid
      });
      emit({type:'control_request',request_id:'submit',request:{subtype:'hook_callback',
        callback_id:'matou-check-prompt',input:{...input,hook_event_name:'UserPromptSubmit'}}});
    } else if (frame.response?.request_id === 'submit') {
      assert.deepEqual(frame.response.response,{});
      emit({type:'control_request',request_id:'expansion',request:{subtype:'hook_callback',
        callback_id:'matou-check-expansion',input:{...input,hook_event_name:'UserPromptExpansion',
          expansion_type:'slash_command',command_name:'petal77',command_args:'qa_keep_226',
          command_source:scenario==='checked-skill-wrong' ? 'userSettings' : 'projectSettings',
          prompt_id:scenario==='checked-skill-old' ? 'old' : 'current'}}});
    } else if (frame.response?.request_id === 'expansion') {
      emit({type:'result',subtype:'success',is_error:false,session_id:sessionId});
    }
    return;
  }
  if (scenario?.startsWith('checked-compact-') && frame.type !== 'control_request') {
    const send = value => emit({...value, session_id:sessionId});
    if (frame.type === 'user') {
      assert.equal(frame.message.content,'/compact Keep the conclusion');
      assert.ok(frame.uuid);
      for (const state of ['queued','started']) send({type:'command_lifecycle', state,
        command_uuid:scenario==='checked-compact-stale'?'old-command':frame.uuid});
      if (scenario === 'checked-compact-fallback') {
        return send({type:'control_request',request_id:'guard-1',
          request:{subtype:'hook_callback',callback_id:'matou-check-prompt',
            input:{hook_event_name:'UserPromptSubmit',session_id:sessionId,prompt:frame.message.content}}});
      }
      send({type:'system', subtype:'status', status:'compacting'});
      send({type:'system', subtype:'status', status:null, compact_result:'success'});
      if (scenario !== 'checked-compact-missing') send({type:'system',subtype:'compact_boundary',
        compact_metadata:{trigger:scenario==='checked-compact-auto'?'auto':'manual'}});
    } else {
      assert.equal(frame.type,'control_response');
      assert.equal(frame.response.request_id,'guard-1');
      assert.equal(frame.response.response.decision,'block');
    }
    return send({type:'result',subtype:'success',is_error:false,num_turns:0});
  }
  if (frame.type === 'control_request') {
    assert.equal(typeof frame.request_id, 'string');
    assert.notEqual(frame.request_id, '');
    if (scenario?.startsWith('checked-model-') && frame.request.subtype === 'get_settings') {
      response('unrelated',{applied:{model:'second-id'}});
      return response(frame.request_id,{applied:{model:applied,effort}});
    }
    if (scenario?.startsWith('checked-model-') && frame.request.subtype==='apply_flag_settings') {
      assert.deepEqual(frame.request,{subtype:'apply_flag_settings',settings:{effortLevel:'high'}});
      if (scenario==='checked-model-drift') applied='second-id';
      if (scenario!=='checked-model-ignore') effort='high';
      return response(frame.request_id,{});
    }
    if (scenario?.startsWith('checked-permission-') && frame.request.subtype === 'set_permission_mode') {
      const mode = frame.request.mode;
      assert.ok(['plan','default'].includes(mode));
      if (scenario.endsWith('-reject')) return emit({...frames.error,response:{...frames.error.response,request_id:frame.request_id}});
      response('unrelated', {mode});
      const status = () => emit({type:'system',subtype:'status',session_id:sessionId,permissionMode:mode,status:null});
      if (scenario.endsWith('-early')) status();
      response(frame.request_id, scenario.endsWith('-empty') ? {} : {mode});
      if (scenario.endsWith('-late')) setTimeout(status, 15);
      return;
    }
    if (frame.request.subtype === 'fixture_barrier') return response(frame.request_id, {});
    if (scenario === 'checked-null' && frame.request.subtype === 'set_permission_mode') {
      return response(frame.request_id, {});
    }
    if (frame.request.subtype === 'interrupt') {
      assert.deepEqual(frame, {...frames.interrupt, request_id: frame.request_id});
      response('unrelated-interrupt', {});
      switch (scenario) {
        case 'interrupt-timeout':
          emit({...frames.result, session_id: sessionId, parent_tool_use_id: 'toolu_background'});
          return;
        case 'interrupt-error':
          emit({type:'control_response',response:{subtype:'error',request_id:frame.request_id,error:'fixture refused interrupt'}});
          return;
        case 'interrupt-result':
          rootResult();
          return;
        case 'interrupt-ack':
          response(frame.request_id, {});
          rootResult();
          return;
        default:
          response(frame.request_id, {});
          return;
      }
    }
    assert.equal(frame.request.subtype, 'set_model');
    assert.equal(frame.request.model, 'fixture-model');
    if (scenario?.startsWith('checked-model-')) {
      if (scenario === 'checked-model-wire') effort='low';
      if (scenario === 'checked-model-reject') return emit({...frames.error,response:{...frames.error.response,request_id:frame.request_id}});
      if (scenario !== 'checked-model-mismatch') applied = scenario === 'checked-model-missing'?null:'second-id';
      return response(frame.request_id,{model:'second-id'});
    }
    if (scenario === 'checked-other-write') {
      emit({type: 'control_request', request_id: 'other', request: {subtype: 'unsupported_example'}});
      // Leave a matching response behind the failing automatic reply.
      return response(frame.request_id, {});
    }
    if (scenario === 'checked-conflict') return system(frames.system.session_id);
    if (scenario === 'checked-type') {
      return emit({type: 'control_response', session_id: 7,
        response: {subtype: 'success', request_id: frame.request_id, response: {}}});
    }
    if (scenario === 'checked-timeout') return response('wrong-id', {});
    if (scenario === 'checked-foreign') {
      response('wrong-id', {});
      return emit({type: 'control_response', session_id: frames.system.session_id,
        response: {subtype: 'success', request_id: frame.request_id, response: {}}});
    }
    if (scenario === 'checked-error') {
      response('wrong-id', {});
      return emit({...frames.error, response: {...frames.error.response, request_id: frame.request_id}});
    }
    if (scenario === 'resume-requests') {
      assistant('77777777-7777-4777-8777-777777777777', 'msg_queued_old', 'Old queued output');
    } else if (scenario === 'late-task-start') {
      taskFrame('started');
    }
    response(frame.request_id, {});
    return;
  }

  if (frame.type === 'control_response') {
    const expectedId = scenario === 'questions' ? 'req_question' : 'req_permission';
    assert.equal(frame.response.request_id, expectedId);
    assert.equal(frame.response.subtype, 'success');
    if (scenario === 'interrupt-with-unconfirmed-permission') return;
    if (scenario === 'long-tool-running') {
      emit({type: 'system', subtype: 'session_state_changed', session_id: sessionId, state: 'running', sdk_host_only: true});
      emit({type: 'tool_progress', session_id: sessionId, tool_use_id: 'toolu_fixture', tool_name: 'Bash', elapsed_time_seconds: 12.6});
      return;
    }
    if (scenario === 'long-tool-progress-only') {
      emit({type: 'tool_progress', session_id: sessionId, tool_use_id: 'toolu_fixture', tool_name: 'Bash', elapsed_time_seconds: 7.2});
      return;
    }
    if (scenario !== 'no-permission-receipt' && !(scenario === 'questions' && prompt === 'cancel')) {
      toolResult(scenario === 'questions' ? 'toolu_question' : 'toolu_fixture', frame.response.response.behavior === 'deny');
    }
    if (scenario === 'worker-background') {
      taskFrame('updated');
      taskFrame('notification');
      taskFrame('idle');
    } else {
      rootResult();
    }
    return;
  }

  assert.deepEqual(frame, {
    ...frames.user, session_id: sessionId,
    message: {role: 'user', content: frame.message.content},
  });
  if (scenario === 'checked-wire-image') {
    const [image] = frame.message.content;
    assert.equal(frame.message.content.length,1);
    assert.equal(image.type,'image');
    assert.equal(image.source.media_type,'image/png');
    return rootResult();
  }
  if (scenario === 'checked-material') {
    const [pre, image, post, doc] = frame.message.content;
    assert.equal(frame.message.content.length, 4);
    assert.deepEqual(pre, {type:'text',text:'前'});
    assert.deepEqual(post, {type:'text',text:'后'});
    assert.equal(image.type,'image');
    assert.equal(doc.type,'document');
    assert.equal(image.source.media_type,'image/png');
    assert.equal(doc.source.media_type,'application/pdf');
    assert.equal(image.source.type, 'base64');
    assert.equal(doc.source.type, 'base64');
    assert.equal(Buffer.from(image.source.data,'base64').subarray(1,4).toString(),'PNG');
    assert.equal(Buffer.from(doc.source.data,'base64').toString(),'%PDF-1.4\n%%EOF');
    return rootResult();
  }
  if (scenario === 'checked-history') return;
  if (scenario === 'checked-model-wire' && typeof frame.message.content === 'string' && frame.message.content.startsWith('hold-status-')) {
    const waiting = frame.message.content !== 'hold-status-running';
    const key = waiting ? frame.message.content.slice('hold-status-'.length) : 'permissionMode';
    const value = key === 'models' ? [] : key === 'account' ? {} : 'default';
    const status = fields => emit({type: 'system', subtype: 'status', session_id: sessionId,
      uuid: require('node:crypto').randomUUID(), status: null, ...fields});
    const cases = {
      ordinary: {}, unknown: {permissionMode: 'future'}, invalid: {permissionMode: null},
      conflict: {permissionMode: 'default', permission_mode: 'plan'},
      changedAccount: {account: {}, permissionMode: 'default'},
      foreign: {session_id: frames.system.session_id, permissionMode: 'default'},
    };
    status({status: 'requesting'});
    status(cases[key] ?? {[key]: value});
    status({status: 'compacting'});
    status({});
    if (waiting) emit(permission());
    const timer = setInterval(() => {
      if (!fs.existsSync(log + '.complete')) return;
      clearInterval(timer);
      if (waiting) emit(frames.cancel);
      status({});
      rootResult();
    }, 10);
    timer.unref();
    return;
  }
  if (scenario === 'checked-model-wire' && frame.message.content === 'hold-for-next-setting') {
    const timer = setInterval(() => {
      if (!fs.existsSync(log + '.complete')) return;
      clearInterval(timer);
      rootResult();
    }, 10);
    timer.unref();
    return;
  }
  prompt = frame.message.content;
  if (log.endsWith('.counts')) { system(); return emit({...permission(), request_id: 'acp-request-0'}); }
  switch (scenario) {
    case 'late-task-start':
      system();
      taskFrame('running');
      rootResult();
      break;
    case 'worker-background':
      system();
      taskFrame('running');
      emit({...frames.stream, session_id: sessionId, uuid: '33333333-3333-4333-8333-333333333330',
        event: {type: 'message_start', message: {id: 'msg_fixture', role: 'assistant', content: []}}});
      emit({...frames.stream, session_id: sessionId});
      emit({...frames.stream, session_id: sessionId});
      emit({...frames.stream, session_id: sessionId, uuid: '33333333-3333-4333-8333-333333333334'});
      taskFrame('started');
      taskFrame('started');
      rootResult();
      rootResult();
      assistant('77777777-7777-4777-8777-777777777777', 'msg_background', 'Late background output', 'toolu_background');
      emit({...permission(), request: {...permission().request, agent_id: 'agent-fixture'}});
      break;
    case 'interrupt-ack':
    case 'interrupt-result':
    case 'interrupt-timeout':
    case 'interrupt-error':
      system();
      break;
    case 'long-tool-running':
      system();
      emit({type: 'system', subtype: 'session_state_changed', session_id: sessionId, state: 'requires_action', sdk_host_only: true});
      emit(permission());
      break;
    case 'long-tool-progress-only':
    case 'resume-requests':
    case 'interrupt-with-unconfirmed-permission':
    case 'permissions':
    case 'no-permission-receipt':
      system();
      emit(permission());
      break;
    case 'questions': {
      system();
      const question = structuredClone(frames.question);
      question.request.input.questions.push({
        question: '需要什么？', header: '需求', options: [{label: '图', description: 'Image'}, {label: '文', description: 'Text'}], multiSelect: true,
      });
      emit(question);
      break;
    }
    case 'hook-and-provider-cancel':
      system();
      hook('toolu_already_allowed', 'allow');
      hook('toolu_already_denied', 'deny');
      hook('toolu_fixture', 'allow');
      emit(permission());
      emit(permission());
      emit({...permission(), request_id: 'req_parallel', request: {...permission().request, tool_use_id: 'toolu_parallel'}});
      hook('toolu_parallel', 'deny');
      emit(frames.cancel);
      break;
    case 'broken-stdin':
      fs.closeSync(0);
      system();
      emit(permission());
      // Keep stdout connected until the adapter has exercised the broken input pipe.
      setInterval(() => {}, 60000);
      break;
    case 'exit-after-init':
      process.exit(7);
      break;
    case 'bad-then-good':
      process.stdout.write('\nnot-json\n');
      system();
      emit({...frames.result, session_id: sessionId});
      break;
    case 'wrong-turn-session':
      system('33333333-3333-4333-8333-333333333333');
      break;
    default:
      system();
      emit({...frames.stream, session_id: sessionId, uuid: '33333333-3333-4333-8333-333333333330',
        event: {type: 'message_start', message: {id: 'msg_fixture', role: 'assistant', content: []}}});
      emit({...frames.stream, session_id: sessionId});
      emit({
        type: 'assistant', session_id: sessionId, parent_tool_use_id: null,
        uuid: '55555555-5555-4555-8555-555555555555',
        message: {role: 'assistant', id: 'msg_fixture', content: [
          {type: 'text', text: '第一行\n第二行'},
        ]},
      });
      emit({...frames.result, session_id: sessionId});
  }
}

if (scenario === 'broken-stdin') {
  // A Node ReadStream retains the standard descriptor on destroy. Read the two
  // frames through the descriptor directly so that close really breaks the pipe.
  const byte = Buffer.alloc(1);
  for (let index = 0; index < 2; index++) {
    const line = [];
    while (fs.readSync(0, byte, 0, 1, null) === 1 && byte[0] !== 10) {
      line.push(byte[0]);
    }
    onLine(Buffer.from(line).toString('utf8'));
  }
} else {
  readline.createInterface({input: process.stdin, crlfDelay: Infinity}).on('line', onLine);
}
