// The registry picks the winning definition. Keep paths and bodies here and
// give the UI a short-lived opaque handle to that particular winner.
import { randomUUID } from 'node:crypto'
import { lstat, realpath } from 'node:fs/promises'
import { resolve } from 'node:path'

const sources = new Map([
  ['project-dsh', 'repo'], ['project-agents', 'repo'],
  ['user-dsh', 'user'], ['user-agents', 'user'],
  ['custom', 'extension'], ['bundled', 'system'],
])

async function identity(skill) {
  if (!skill?.path || skill.provider !== 'filesystem' || !sources.has(skill.source)) return
  try {
    const info = await lstat(skill.path, { bigint: true })
    if (!info.isFile()) return
    return JSON.stringify([skill.name, skill.provider, skill.source, skill.path,
      await realpath(skill.path), skill.resourceBase, skill.invocation, skill.description,
      ...[info.dev, info.ino, info.size, info.mtimeNs, info.ctimeNs].map(String)])
  } catch {
    return undefined
  }
}

export function attachSkills(ctx, agent, transport, signal, api) {
  const { isUserInvocable, isSkillName, renderSkillContent, createUserMessage } = api
  const { id: sessionId, createdAt: created, cwd } = agent.session.header
  const lookup = { scope: agent, cwd, signal }
  const grants = new Map()
  let revision = 0
  let pending
  const live = () => !signal.aborted && ctx.agents.get(sessionId) === agent
  const canInvoke = skill => !!skill && isSkillName(skill.name) && isUserInvocable(skill)
    && ctx.commands.find(agent, skill.name) === undefined && !!ctx.get('tools')?.get('skill', agent)

  function publish(rows) {
    if (live()) transport.notify('matou/skills', { sessionId, created, rows })
  }
  async function refresh(epoch) {
    const registry = ctx.get('skills')
    if (!live() || !registry) return
    const snapshot = await registry.snapshot(lookup)
    if (!snapshot.complete || !live() || epoch !== revision) return
    const rows = []
    for (let i = 0; i < snapshot.skills.length; i += 16) {
      const batch = snapshot.skills.slice(i, i + 16).filter(canInvoke)
      const ids = await Promise.all(batch.map(identity))
      if (!live() || epoch !== revision) return
      batch.forEach((skill, j) => {
        if (!ids[j]) return
        rows.push({ name: skill.name, source: sources.get(skill.source), ticket: randomUUID(), id: ids[j] })
      })
    }
    if (epoch !== revision) return
    for (const row of rows) grants.set(row.ticket, row)
    publish(rows.map(({ id, ...row }) => row))
  }
  function invalidate() {
    grants.clear()
    const epoch = ++revision
    publish([])
    setImmediate(() => refresh(epoch).catch(() => {
      if (epoch === revision) grants.clear()
    }))
  }
  ctx.on('skills/change', invalidate)
  ctx.on('internal/service', key => {
    if (['skills', 'tools', 'commands'].includes(key)) invalidate()
  })
  setImmediate(invalidate)

  // DSH scans the entire message for gestures and can silently skip a missing
  // skill. Inspect the official middleware's output before the model request.
  // No matching native injection means no ordinary-message fallback.
  ctx.on('agent/pre-step', async ({ agent: current, messages }, next) => {
    const decision = await next()
    if (current !== agent || decision.kind !== 'enter') return decision
    const inputs = messages.filter(m => m.source.kind === 'user')
    if (!inputs.length) return decision
    const injected = decision.messages.filter(m => m.source.kind === 'skill-invocation')
    const op = pending
    if (!op || !inputs.some(m => m.id === op.messageId)) {
      // An ordinary mention, code example or path is not an invocation.
      if (!injected.length) return decision
      return { ...decision, messages: decision.messages.filter(m => m.source.kind !== 'skill-invocation') }
    }
    const proof = injected[0]
    if (!live() || inputs.length !== 1 || injected.length !== 1
        || grants.get(op.row.ticket) !== op.row || proof.source.name !== op.row.name
        || proof.source.form !== 'instructions' || proof.content.length !== 1
        || proof.content[0].text !== op.instructions || op.expired) {
      op.finish(false)
      if (op.expired) pending = undefined
      return { kind: 'reject' }
    }
    op.injected = proof.id
    return decision
  }, true)
  ctx.on('session/event', (session, event) => {
    if (!pending || session !== agent.session) return
    if (event.type === 'user/message' && event.data.source?.kind === 'skill-invocation'
        && pending.injected && event.data.id === pending.injected) pending.finish(true)
    if (event.type === 'turn/end') {
      // Once the official middleware accepted the instruction an absent
      // receipt is ambiguous. Never offer a blind resend.
      pending.finish(pending.injected ? 'unknown' : false)
      if (pending.expired) pending = undefined
    }
  })
  return async function invoke({ name, ticket, text, preview }) {
    const row = grants.get(ticket)
    const gestures = typeof text === 'string' && [...text.matchAll(/(?:^|\s)\/([a-z0-9]+(?:-[a-z0-9]+)*)(?=\s|$)/g)]
    if (!row || row.name !== name || pending) return
    if (!preview && (!gestures || gestures.length !== 1
        || gestures[0][1] !== name || !text.trimStart().startsWith('/' + name))) return
    const current = await ctx.workingDirectory.ensure(agent, signal)
    if (resolve(current) !== resolve(cwd)) return
    const skill = await ctx.get('skills').get(name, lookup)
    if (!canInvoke(skill) || await identity(skill) !== row.id || grants.get(ticket) !== row
        || !live() || agent.phase.kind !== 'idle') {
      invalidate()
      return
    }
    if (preview === true) {
      const body = renderSkillContent(skill)
      return typeof body === 'string' && Buffer.byteLength(body) <= 65536 ? body : undefined
    }
    const message = createUserMessage({ source: { kind: 'user' }, content: [{ type: 'text', text }] })
    const { promise, resolve: finish } = Promise.withResolvers()
    const op = { row, messageId: message.id, instructions: renderSkillContent(skill), finish }
    pending = op
    const timer = setTimeout(() => {
      op.expired = true
      finish('unknown')
    }, 10000)
    try {
      agent.followup(message)
      const result = await promise
      if (result === 'unknown') return null
      if (result) return message.id
    } finally {
      clearTimeout(timer)
      if (!op.expired) pending = undefined
    }
  }
}
