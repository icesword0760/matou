// A profile probe can inspect the active reader's history, but cannot create
// or resume a root. The interactive profile must pass the same checks before
// its TUI is injected, then report the *mounted* agent's effective values.
import { readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { route, permission, quiescent, readSelection } from './writer.mjs'

export const name = 'matou-handoff'
export const inject = ['matouResume', 'agents', 'workingDirectory', 'llm', 'goals',
  'jobs', 'approval', 'permissionPresets', 'planMode', 'settings', 'credentials']

function check(ok) {
  if (!ok) throw new Error('Cannot confirm session settings')
}

export async function apply(ctx, config) {
  const { expected, probe, runId } = config
  const store = ctx.get('matouResume')
  const progress = stage => {
    if (probe) writeFileSync(new URL('./probe-stage', import.meta.url), stage, { mode: 0o600 })
  }
  const expectedProvider = expected.provider || 'deepseek-official'
  progress('route')
  check(await route(ctx, expectedProvider) === expected.credentialSource && expected.cwd === resolve(process.cwd()))
  progress('permission')
  const preset = ctx.get('permissionPresets').resolve(expected.permission)
  check(['workspace-write', 'read-only'].includes(expected.permission)
    && preset?.sandbox === expected.permission && preset.approval === 'ask')
  const llm = ctx.get('llm')
  progress('model')
  const callRequest = { model: expected.model, provider: expectedProvider }
  if (expected.effort != null) callRequest.reasoningEffort = expected.effort
  const selected = await llm.resolveCallConfig(callRequest)
  check(selected.provider === expectedProvider && selected.model === expected.model
    && (expected.effort == null || selected.reasoningEffort === expected.effort))
  store.expect(expected)
  if (probe) {
    progress('history')
    const persisted = await store.inspect()
    progress('effort')
    const resolved = await llm.resolveCallConfig(persisted)
    check(resolved.model === expected.model
      && (expected.effort == null || resolved.reasoningEffort === expected.effort))
    if (config.terminal) {
      progress('terminal')
      // A configuration dump can succeed even when the installed TUI cannot
      // load its own dependencies. Import the module without invoking apply.
      const profile = ctx.get('profileContext')
      const fromProfile = createRequire(resolve(profile.dir, 'package.json'))
      const path = fromProfile.resolve('@deepseek-harness-tui/dsh-tui/package.json')
      const entry = JSON.parse(readFileSync(path, 'utf8')).exports['.'].import
      const tui = await import(pathToFileURL(resolve(dirname(path), entry)).href)
      check(typeof tui.apply === 'function'
        && Object.values(tui.Config.dict).some(field => field.meta.volatile === true))
    }
    // Let the launcher finish mounting the profile and dispose its services
    // (including provider HTTP connections) before the process exits.
    progress('shutdown')
    const exit = ctx.get('appExit')
    const ready = ctx.get('appReady')
    check(typeof exit === 'function' && typeof ready?.onReady === 'function')
    ready.onReady(() => {
      progress('complete')
      exit(0)
    })
    return
  }

  let last, proof, selection
  // The TUI reads recapOnOpen from its own settings file, not the launch
  // patch. Opening a verified root must not spend tokens on a side request.
  // After admission the normal user-initiated /recap remains available.
  ctx.on('llm/stream', (options, next) => {
    if (!proof && options.messages?.some(m => m.source?.kind === 'dsh-tui-recap')) {
      throw new Error('Session handoff in progress')
    }
    return next()
  })
  function request() {
    try {
      const nonce = readFileSync(new URL('./request', import.meta.url), 'utf8')
      return /^[0-9a-f-]{36}$/.test(nonce) ? nonce : undefined
    } catch (e) {
      return e.code === 'ENOENT' ? runId : undefined
    }
  }

  ctx.provide('matouWriter', {
    async attest(agent) {
      const nonce = request()
      if (!nonce || !store.verified()) return
      try {
        const header = agent.session.header
        const before = agent.session.seq
        check(header.id === expected.sessionId && header.createdAt === expected.created
          && quiescent(ctx, agent))
        // Native menus can change settings without starting a turn. Refresh
        // on those changes and on every new challenge, not on every poll.
        const current = () => JSON.stringify([agent.model.current(), permission(ctx, agent),
          ctx.get('planMode').get(agent).active])
        const key = current()
        if (nonce === last && key === selection) return proof
        await ctx.get('sessionPersistence').flush()
        const { selected, exact, directory, official, credentialSource } = await readSelection(ctx, agent, expectedProvider)
        const mode = permission(ctx, agent)
        const effortOk = expected.effort == null
          ? (selected.reasoningEffort == null || typeof selected.reasoningEffort === 'string')
          : exact.reasoning?.efforts?.some(e => e.id === selected.reasoningEffort)
        check(official && credentialSource === expected.credentialSource && mode && effortOk
          && resolve(directory) === expected.cwd && before === agent.session.seq
          && quiescent(ctx, agent) && nonce === request() && current() === key)
        const state = { sessionId: header.id, provider: selected.provider, created: header.createdAt,
          cwd: directory, credentialSource, model: selected.model,
          effort: selected.reasoningEffort ?? null, permission: mode,
          plan: ctx.get('planMode').get(agent).active }
        // Never publish a launch expectation in place of the actual reading.
        if (!proof) {
          check(nonce === runId && Object.keys(state).every(k => {
            if (k === 'provider') return state.provider === expectedProvider
            if (k === 'effort' && expected.effort == null) return true
            return state[k] === expected[k]
          }))
        }
        proof = { nonce, state }
        last = nonce
        selection = key
        return proof
      } catch {
        return { nonce, rejected: true }
      }
    },
  })
}
