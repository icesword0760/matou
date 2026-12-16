// Use the SDK's event-sourced goal service. Its slash parser treats every
// unrecognized subcommand as an objective, including "status".
import { randomUUID } from 'node:crypto'

export function attachGoals(ctx, agent, wire, signal, command, checkLive) {
  const { id: sessionId, createdAt: created } = agent.session.header
  const registered = ctx.commands.find(agent, 'goal')
  if (registered?.definitionId !== command || !ctx.get('goals')) return
  let retired = false
  let issued
  function read() {
    checkLive(sessionId)
    if (retired || ctx.commands.find(agent, 'goal') !== registered) return
    const service = ctx.get('goals')
    if (!service) return
    const current = service.get(agent)
    const signature = JSON.stringify(current ?? null)
    if (issued?.signature !== signature) {
      // Pause targets the continuing objective. A new driver round updates
      // its counter, but does not replace that objective or its revision.
      const last = issued?.current
      const sameRun = current?.phase === 'active' && current.activation === 'armed'
        && last?.phase === 'active' && last.activation === 'armed'
        && last.id === current.id && last.revision === current.revision
        && last.objective === current.objective && last.maxGoalRounds === current.maxGoalRounds
      const ticket = sameRun ? issued.view.ticket : randomUUID()
      const view = current ? {
        ticket,
        phase: current.phase === 'active' && current.activation !== 'armed' ? 'inactive' : current.phase,
        objective: current.objective,
        rounds: current.roundsStarted,
        limit: current.maxGoalRounds,
      } : { ticket, phase: 'none', objective: '', rounds: 0, limit: 0 }
      issued = { signature, view, current }
    }
    return issued
  }
  function publish() {
    if (signal.aborted) return
    let goal
    try { goal = read()?.view } catch { issued = undefined }
    wire.notify('matou/goal', { sessionId, created, goal })
  }
  ctx.on('internal/service', key => {
    if (!['commands', 'goals'].includes(key)) return
    retired = true
    publish()
  })
  for (const event of ['goal/changed', 'goal/activation-changed']) {
    ctx.on(event, ({ agent: source }) => { if (source === agent) setImmediate(publish) })
  }
  ctx.on('session/event', (session, event) => {
    if (session === agent.session && event.type === 'user/message'
        && event.data.source?.kind === 'goal') setImmediate(publish)
  })
  setImmediate(publish)

  return async function mutate({ id, ticket, action, objective, rounds }) {
    const reject = () => ({ id, status: 'rejected' })
    const state = read()
    if (!state || state.view.ticket !== ticket) return reject()
    const { current, view } = state
    if (agent.phase.kind !== 'idle' && action !== 'pause') return reject()
    const service = ctx.get('goals')
    const ref = current && { id: current.id, revision: current.revision }
    let changed
    // No await between identity check and compare-and-set. Only explicit
    // start and resume authorize the native driver to run additional rounds.
    try {
      switch (action) {
        case 'start':
          if (current && current.phase !== 'complete' || ![1, 3, 10].includes(rounds)) return reject()
          changed = service.create(agent, { objective, maxGoalRounds: rounds })
          break
        case 'edit':
          if (!current || ['complete', 'active'].includes(view.phase)) return reject()
          changed = service.edit(agent, ref, { objective })
          break
        case 'extend':
          if (!current || ['complete', 'active'].includes(view.phase) || view.rounds < view.limit) return reject()
          changed = service.edit(agent, ref, { maxGoalRounds: view.limit + 3 })
          break
        case 'pause':
          if (current?.phase !== 'active') return reject()
          changed = service.pause(agent, ref)
          break
        case 'resume':
          if (!['paused', 'blocked', 'inactive'].includes(view.phase) || view.rounds >= view.limit) return reject()
          changed = service.resume(agent, ref)
          break
        case 'clear':
          if (!current || view.phase === 'active') return reject()
          service.clear(agent, ref)
          break
        default: return reject()
      }
      const next = read()
      if (!next || next.view.ticket === ticket || (changed
        ? changed.id !== next.current?.id || changed.revision !== next.current?.revision
        : next.current !== undefined)) return { id, status: 'unknown' }
      await ctx.sessionPersistence.flush()
      return { id, status: 'applied', goal: next.view }
    } catch {
      return { id, status: read()?.view.ticket === ticket ? 'rejected' : 'unknown' }
    } finally {
      publish()
    }
  }
}
