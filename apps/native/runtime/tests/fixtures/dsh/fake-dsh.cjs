const readline = require('node:readline')
const fs = require('node:fs')

const mode = process.env.MATOU_DSH_FIXTURE_MODE || ''
const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })

function send(frame) {
  process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', ...frame })}\n`)
}

function notify(method, params) {
  send({ method, params })
}

function sendRequest(id, method, params) {
  send({ id, method, params })
}

if (mode === 'partial') {
  process.stdout.write('{"jsonrpc":"2.0","id":1,"result"')
  setTimeout(() => process.exit(0), 20)
}

input.on('line', (line) => {
  const request = JSON.parse(line)
  const log = process.env.MATOU_DSH_FIXTURE_LOG
  if (log?.endsWith('.counts')) {
    const prompt = request.method === 'session/prompt'
    fs.appendFileSync(log, (prompt ? (line.includes('"delta"') ? 'body2' : 'wrong') : request.method) + '\n')
    if (prompt) return send({id: request.id, error: {code: -32603, message: 'local failure'}})
  } else if (log) fs.appendFileSync(log, line + '\n')
  if (request.method === 'initialize') {
    if (mode === 'missing-server-info') {
      send({ id: request.id, result: {} })
      return
    }
    if (mode === 'delayed-initialize') {
      // Slower than the adapter's 100 ms read slice; a real DSH boot takes
      // hundreds of milliseconds before it answers initialize.
      setTimeout(() => {
        send({ id: request.id, result: { serverInfo: { name: 'fixture-dsh-sdk', version: '0.0.1' } } })
      }, 250)
      return
    }
    send({ id: request.id, result: { serverInfo: { name: 'fixture-dsh-sdk', version: '0.0.1' } } })
    return
  }
  if (request.method === 'session/resume') {
    if (mode === 'resume-events') {
      notify('session.event', { sessionId: 'other-session', event: { type: 'assistant/message', seq: 1, data: { message: { content: [{ type: 'text', text: 'stale' }] } } } })
    }
    if (mode === 'resume-rejected') {
      send({ id: request.id, error: { code: -32010, message: 'session is occupied' } })
    } else {
      send({ id: request.id, result: {} })
    }
    return
  }
  if (request.method === 'session/prompt') {
    const sessionId = request.params.sessionId
    if (mode === 'events') {
      const event = (type, seq, data) => notify('session.event', { sessionId, event: { type, seq, data } })
      event('turn/start', 1, { turn: 1 })
      event('user/message', 2, { message: { content: [{ type: 'text', text: 'user text' }] } })
      event('assistant/message', 3, { message: { content: [{ type: 'text', text: 'assistant text' }] } })
      event('tool/call', 4, { callId: 'call-1', name: 'Read', arguments: '{"path":"fixture"}' })
      event('tool/result', 5, { message: { toolCallId: 'call-1', content: [{ type: 'text', text: 'tool output' }] } })
      event('turn/end', 6, { turn: 1, reason: { kind: 'completed' } })
      notify('subagent.started', { parentSessionId: sessionId, childSessionId: 'child-1' })
      notify('subagent.finished', { provider: 'fixture', agentId: 'child-1', parentSessionId: sessionId, childSessionId: 'child-1', status: 'ok', stopReason: { kind: 'completed' } })
    }
    if (mode === 'usage') {
      const event = (type, seq, data) => notify('session.event', { sessionId, event: { type, seq, data } })
      const usage = { inputTokens: 138, cacheReadTokens: 23936, cacheWriteTokens: 0, outputTokens: 690, totalTokens: 24764 }
      const chunk = usage => ({ type: 'chunk', chunk: { type: 'usage', usage } })
      event('assistant/message', 1, { message: { content: 'settled' }, usage, stream: [chunk(usage)] })
      event('assistant/message', 2, { message: { content: 'no usage reported' } })
      event('assistant/attempt', 3, { stream: [chunk(usage), chunk({ inputTokens: 19, cacheWriteTokens: 1, outputTokens: 3 })] })
      event('assistant/message', 4, { message: { content: 'incomplete counters' }, usage: { inputTokens: 10 } })
    }
    if (mode === 'status-before-turn') {
      const event = (type, seq, data) => notify('session.event', { sessionId, event: { type, seq, data } })
      notify('session.status', { sessionId, status: 'running' })
      event('turn/start', 1, { turn: 1 })
      setTimeout(() => {
        event('assistant/message', 2, { message: { content: [{ type: 'text', text: 'status ordered assistant text' }] } })
        event('turn/end', 3, { turn: 1, reason: { kind: 'completed' } })
      }, 100)
    }
    if (mode === 'direct-user-message') {
      const event = (type, seq, data) => notify('session.event', { sessionId, event: { type, seq, data } })
      event('turn/start', 1, { turn: 1 })
      event('user/message', 2, { id: 'direct-user-1', role: 'user', content: [{ type: 'text', text: 'direct user text' }], source: { kind: 'user' } })
      event('turn/end', 3, { turn: 1, reason: { kind: 'completed' } })
    }
    if (mode === 'internal-user-message') {
      const event = (type, seq, data) => notify('session.event', { sessionId, event: { type, seq, data } })
      event('turn/start', 1, { turn: 1 })
      event('user/message', 2, { id: 'internal-system', content: [{ type: 'text', text: '<system-reminder>internal rules</system-reminder>' }], source: { kind: 'system' } })
      event('user/message', 3, { id: 'internal-context', content: [{ type: 'text', text: 'Time sampled while preparing turn 1' }], source: { kind: 'context' } })
      event('user/message', 4, { id: 'real-user', content: [{ type: 'text', text: '真实用户消息' }], source: { kind: 'user' } })
      event('turn/end', 5, { turn: 1, reason: { kind: 'completed' } })
    }
    if (mode === 'turn-error') {
      const event = (type, seq, data) => notify('session.event', { sessionId, event: { type, seq, data } })
      event('turn/start', 1, { turn: 1 })
      event('turn/end', 2, {
        turn: 1,
        reason: {
          kind: 'error',
          error: {
            message: 'llm-deepseek: no API key for provider route "deepseek-official"',
            code: 'MISSING_CREDENTIAL',
          },
        },
      })
    }
    if (mode === 'interactions' || mode === 'question-cancel') {
      sendRequest('approval-1', 'approval/request', { sessionId, toolName: 'Write', callId: 'call-approval', reason: 'fixture approval' })
      sendRequest('question-1', 'user-question/ask', { requestId: 'question-1', sessionId, questions: [
        { id: 'q1', question: 'Continue?', options: [{ label: 'Yes' }, { label: 'No' }] },
        { id: 'q2', question: 'Anything else?', options: [] },
      ] })
      if (mode === 'question-cancel') notify('user-question.cancelled', { requestId: 'question-1', sessionId })
    }
    send({ id: request.id, result: { messageId: 'fixture-message-1' } })
    return
  }
  if (request.method === 'session/query') {
    send({ id: request.id, result: { kind: 'command', execution: { commandId: 'cmd-1', status: 'completed' } } })
    notify('session.query.completed', { sessionId: request.params.sessionId, commandId: 'cmd-1', finalResponse: 'command complete', finishReason: 'completed' })
    return
  }
  if (request.method === 'session/wait') {
    if (mode === 'approval-during-wait') {
      sendRequest('pending', 'approval/request', { sessionId: request.params.sessionId, toolName: 'Write' })
    }
    send({ id: request.id, result: {} })
    return
  }
  if (request.method === 'shutdown') {
    send({ id: request.id, result: {} })
    setTimeout(() => process.exit(0), 5)
  }
})
