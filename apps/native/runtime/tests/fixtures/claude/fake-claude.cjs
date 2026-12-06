'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const readline = require('node:readline');
const frames = require('./protocol.json');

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
const input = readline.createInterface({input: process.stdin, crlfDelay: Infinity});
let initialized = false;
input.on('line', (line) => {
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

  assert.deepEqual(frame, {
    ...frames.user, session_id: sessionId,
    message: {role: 'user', content: frame.message.content},
  });
  switch (scenario) {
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
});
