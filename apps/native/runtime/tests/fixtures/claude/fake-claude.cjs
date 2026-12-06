'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const readline = require('node:readline');
const frames = require('./protocol.json');
const lifecycle = require('./lifecycle.json');

const args = process.argv.slice(2);
const flags = [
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
  fs.appendFileSync(log, JSON.stringify(value) + '\n');
}
function emit(frame) {
  process.stdout.write(JSON.stringify(frame) + '\n');
}
function response(id, payload) {
  emit({type: 'control_response', response: {subtype: 'success', request_id: id, response: payload}});
}
function system(id = sessionId) {
  emit({...frames.system, session_id: id});
}

record({args, cwd: process.cwd()});
let initialized = false;
let prompt;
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
    if (scenario === 'exit-before-init') process.exit(9);
    if (scenario === 'no-init') {
      system();
      response('unrelated-request', frames.initialized.response.response);
      return;
    }
    if (scenario === 'wrong-early-session') system(frames.system.session_id);
    if (mode === '--resume' && scenario !== 'wrong-early-session') system();
    response(frame.request_id, frames.initialized.response.response);
    if (scenario === 'partial') process.stdout.write('{"type":');
    return;
  }

  if (frame.type === 'control_request') {
    assert.equal(typeof frame.request_id, 'string');
    assert.notEqual(frame.request_id, '');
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
  prompt = frame.message.content;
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
