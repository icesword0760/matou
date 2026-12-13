// Run under an empty HOME and a network-denying sandbox. Only the installed
// engine and Session are real. No CLI, adapter, user profile or model is used.
import { execFileSync } from 'node:child_process'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

const [modules, fixture] = process.argv.slice(2)
const plugin = name => import(pathToFileURL(join(modules, '@deepseek-ai', name, 'lib/index.js')))
const { default: Engine } = await plugin('dsh-compaction-basic')
const { Session } = await plugin('dsh-session')
const { main, policy } = JSON.parse(readFileSync(fixture, 'utf8'))
assert.equal(main.model, main.provider.startsWith('matou-') ? 'fixture-A' : 'dsh-main')
assert.equal(policy.summarizationModel, 'summary-b')
assert.notEqual(policy.summarizationProvider, main.provider)
const signal = new AbortController().signal

function verify(view, mode) {
  assert.equal(view.id, 'isolated')
  assert.deepEqual(view.requestHeader().config, main)
  const text = JSON.stringify(view.surface.nodes.map(seq => view.deriveEventMessage(view.eventAt(seq))))
  assert.equal(text.includes('TAIL'), true)
  assert.equal(text.includes('B-OK'), mode !== 'empty')
  assert.equal(text.includes('OLD'), mode === 'empty')
}

if (process.argv[4] === '--cold') {
  const { id, events, mode } = JSON.parse(readFileSync(0, 'utf8'))
  verify(new Session(id, events), mode)
  process.exit(0)
}

for (const mode of ['manual', 'auto', 'empty']) {
  const session = new Session('isolated')
  session.append('request/header', { reason: 'initial', header: { config: main } })
  for (const text of ['OLD', 'TAIL']) {
    session.append('user/message', {
      id: text, source: { kind: 'user' }, role: 'user', content: [{ type: 'text', text }],
    }, { surfaceOp: 'append' })
  }
  const agent = { session, options: main, runMaintenance: run => run(signal) }
  let calls = 0
  const engine = new Engine({
    reflect: { provide() {} }, on() {}, logger: { info() {} }, get() {}, waterfall: () => false,
    sessions: { async flush() {} },
    tokenMeter: {
      measure(s) {
        // The recent message alone covers the configured retention ratio.
        const nodes = s.surface.nodes.map((seq, index) => {
          const tokens = index ? 12000 : s.surface.replaceGeneration ? 50 : 51000
          return { seq, tokens, heuristicTokens: tokens }
        })
        return { totalTokens: nodes.reduce((sum, n) => sum + n.tokens, 0), nodes }
      },
      estimateMessage: () => 50,
    },
    llm: {
      resolveModelInfo: async () => ({ context: { contextWindow: 64000 } }),
      async *stream(request) {
        calls++
        assert.equal(request.purpose, 'compaction')
        assert.equal(request.provider, policy.summarizationProvider)
        assert.equal(request.model, policy.summarizationModel)
        assert.equal(request.messages[0].content[0].text, 'OLD')
        yield { type: 'block-end', index: 0, block: { type: 'text', text: mode === 'empty' ? ' ' : 'B-OK' } }
        yield { type: 'finish', reason: 'stop' }
      },
    },
  }, policy)
  if (mode === 'auto') {
    session.append('turn/start', { turn: 1 })
    await engine.compactIfNeeded(agent, 'pressure', signal)
    session.append('turn/end', { turn: 1 })
  } else if (mode === 'empty') {
    await assert.rejects(() => engine.compactNow(agent, signal), /manual compaction could not produce a smaller summary/)
  } else {
    await engine.compactNow(agent, signal)
  }
  assert.equal(calls, 1)
  const events = Array.from({ length: session.seq }, (_, i) => session.eventAt(i))
  verify(session, mode)
  execFileSync(process.execPath, [process.argv[1], modules, fixture, '--cold'], {
    input: JSON.stringify({ id: session.id, events, mode }), timeout: 5000,
  })
  console.log(mode, 'summary-b called once, main and tail retained, cold process replay verified')
}
