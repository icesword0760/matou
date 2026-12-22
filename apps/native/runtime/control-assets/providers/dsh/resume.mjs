// Native JSONL remains the only writer. The agent loop may append recovery
// events before publishing a resumed agent, so validate the *owned* handle
// before returning it to that loop, not just the result of session/resume.
import { createRequire } from 'node:module'
import { realpathSync } from 'node:fs'
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

const fromDsh = createRequire(realpathSync(process.argv[1]))
const load = name => import(pathToFileURL(fromDsh.resolve('@deepseek-ai/' + name)).href)
const jsonl = await load('dsh-session-persistence-jsonl')
const { SessionPersistence } = await load('dsh-session-persistence')
const { foldGoal } = await load('dsh-goal')

export const name = 'matou-resume'
export const Config = jsonl.Config

function check(ok) {
  if (!ok) throw new Error('Cannot verify the saved session')
}

function checkIdle(events, expected) {
  let pending = 0
  let active = false
  for (const { type, data } of events) {
    if (type === 'agent/inbox/spliced') {
      pending += data.inserted.length - (data.removedCount ?? 0)
      check(Number.isSafeInteger(pending) && pending >= 0)
    }
    if (type === 'turn/start') active = true
    if (type === 'turn/end') active = false
  }
  check(!active && !pending)
  // The terminal selects a preset before mounting the session. Refuse before
  // exposing a writer if replay would start it with different settings.
  if (expected.permission) {
    const expectedProvider = expected.provider || 'deepseek-official'
    const last = type => events.findLast(e => e.type === type)?.data
    const latest = last('model/selection')
    check(latest?.provider === expectedProvider && latest.model === expected.model
      && (latest.reasoningEffort === undefined || expected.effort == null || latest.reasoningEffort === expected.effort)
      && last('permission/preset')?.preset === expected.permission
      && last('sandbox/mode')?.mode === expected.permission
      && last('approval/policy')?.policy === 'ask'
      && (last('plan/mode')?.active ?? false) === expected.plan)
  }
  return foldGoal(events).goal
}

export async function apply(ctx, config) {
  const isolated = ctx.isolate('sessionPersistence')
  await isolated.plugin(jsonl, config).await()
  const backend = isolated.get('sessionPersistence')
  check(backend)
  let expected, savedGoal, verified = false
  function exact(header) {
    check(header?.id === expected.sessionId && header.version === 4
      && header.createdAt === expected.created && header.isSeeded === false
      && !header.origin && !header.parentSession && resolve(header.cwd) === expected.cwd)
  }

  class CheckedStore extends SessionPersistence {
    locate(...args) { return backend.locate(...args) }
    list(...args) { return backend.list(...args) }
    stat(...args) { return backend.stat(...args) }
    flush(...args) { return backend.flush(...args) }
    create(header, options) {
      // A missing root must never turn a resume into a new conversation.
      check(verified && header.parentSession)
      return backend.create(header, options)
    }
    async open(id, access, options) {
      if (access === 'read') return backend.open(id, access, options)
      check(!verified && expected && id === expected.sessionId && access === 'write')
      const saved = await backend.stat(id, options)
      exact(saved?.header)
      // Never request migration of a historical generation on this path.
      check(saved.location?.path === backend.locate(saved.header).path)
      const handle = await backend.open(id, access, options)
      try {
        exact(handle.header)
        const current = await backend.stat(id, options)
        check(current?.revision === saved.revision && current.location?.path === saved.location.path)
        savedGoal = checkIdle((await handle.read(0, undefined, options)).events, expected)
        verified = true
        return handle
      } catch (error) {
        await handle.close()
        throw error
      }
    }
  }
  new CheckedStore(ctx)
  ctx.provide('matouResume', {
    expect(identity) {
      check(!expected && Number.isSafeInteger(identity.created) && identity.created > 0)
      expected = identity
    },
    verified: () => verified,
    async inspect() {
      check(!verified && expected)
      const saved = await backend.stat(expected.sessionId)
      exact(saved?.header)
      check(saved.location?.path === backend.locate(saved.header).path)
      const reader = await backend.open(expected.sessionId, 'read')
      try {
        exact(reader.header)
        const events = (await reader.read(0)).events
        checkIdle(events, expected)
        return events.findLast(e => e.type === 'model/selection').data
      } finally { await reader.close() }
    },
    savedGoal: () => savedGoal,
  })
}
