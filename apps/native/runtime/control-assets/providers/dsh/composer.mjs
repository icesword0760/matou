// One SDK server and one root per card. Keep SDK approval/question traffic
// on its original transport. No command may fall through to session/query.
import { createRequire } from 'node:module'
import { realpathSync } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'
import { attachSkills } from './skills.mjs'
import { attachGoals } from './goals.mjs'
import { archiveOffset, stageArchive } from './archive.mjs'
import { route, permission, quiescent, readSelection } from './writer.mjs'
import { attachMtInstructions, attachMtShellEnvironment, hasManagedMtEnvironment } from './instructions.mjs'

const fromDsh = createRequire(realpathSync(process.argv[1]))
const load = name => import(pathToFileURL(fromDsh.resolve('@deepseek-ai/' + name)).href)
const { HarnessSdkJsonRpcServer } = await load('dsh-sdk-jsonrpc-server')
const { JsonRpcLineTransport } = await load('dsh-sdk-protocol')
const { createUserMessage } = await load('dsh-llm')
const { isSkillName, isUserInvocable, renderSkillContent } = await load('dsh-skill')
const categories = await load('dsh-command-feedback').then(m => m.FEEDBACK_CATEGORIES).catch(() => null)
const archiveSdk = await load('dsh-session-log-export').catch(() => null)
const defaultProvider = 'deepseek-official'
const isSupportedProvider = name => name === defaultProvider || (typeof name === 'string' && /^matou-[0-9a-f]{16}$/.test(name))
const definitions = {
  compact: '@deepseek-ai/dsh-command-compact',
  plan: '@deepseek-ai/dsh-plan-mode',
  permission: '@deepseek-ai/dsh-permission-presets',
  goal: '@deepseek-ai/dsh-command-goal',
  feedback: '@deepseek-ai/dsh-command-feedback',
}

// A feedback record can authorize replay of the entire native history.
// Never infer local-only behavior just from the absence of the service.
function feedbackPreview(ctx, session) {
  if (!Array.isArray(categories) || typeof ctx.get('sessionFeedback')?.record !== 'function') return
  const backend = ctx.get('sessionTelemetry')
  const sharing = backend?.sharing
  const offset = session.seq
  if (!Number.isSafeInteger(offset) || offset < 0) return
  if (sharing === 'disabled' || (!backend && process.env.DSH_TELEMETRY_DISABLED)) {
    return { includeHistory: false, offset }
  }
  if (sharing === 'feedback-only' && !process.env.DSH_TELEMETRY_OTLP_URL) {
    return { includeHistory: true, offset }
  }
}

export const name = 'matou-composer'
export const inject = ['agents', 'workingDirectory', 'commands', 'sessionPersistence']

function check(ok) {
  if (!ok) throw new Error('Session capability unavailable or changed')
}

// The SDK's default resume setup selects the initialize model even when
// the session already has a different native selection. Give this server
// its own view of the public agent factory. The persisted projection wins.
function serverContext(ctx, getProvider) {
  if (!ctx.get('matouResume')) return ctx
  const factory = new Proxy(ctx.agents, {
    get(agents, key) {
      if (key !== 'resume') return Reflect.get(agents, key)
      return ({ setup, ...options }) => agents.resume({
        ...options,
        setup: (_, restored) => {
          check(ctx.get('matouResume').verified()
            && restored.model.current()?.provider === getProvider())
        },
      })
    },
  })
  return new Proxy(ctx, {
    get: (base, key) => key === 'agents' ? factory : Reflect.get(base, key),
  })
}

export function apply(ctx, config = {}) {
  let provider = defaultProvider
  const wire = new JsonRpcLineTransport(process.stdin, process.stdout)
  const server = new HarnessSdkJsonRpcServer(serverContext(ctx, () => provider), wire, { maxTokensAsSuccess: true })
  ctx.provide('sdkSessionActivation', { ready: true })
  const lifetime = new AbortController()
  let cwd, agent, issued, invokeSkill, mutateGoal, mtDispose, mtEnvironmentReady = false, locked = false
  const runId = typeof config?.runId === 'string' ? config.runId : ''
  const mtInstructions = (() => {
    if (!hasManagedMtEnvironment(process.env, runId)) return undefined
    try { return readFileSync(new URL('./dsh-system-message.md', import.meta.url), 'utf8') } catch { return undefined }
  })()
  if (mtInstructions) {
    ctx.inject(['shellEnv'], shellCtx => {
      const dispose = attachMtShellEnvironment(shellCtx, process.env, runId, candidate =>
        !lifetime.signal.aborted && !!agent && candidate === agent)
      mtEnvironmentReady = typeof dispose === 'function'
      shellCtx.effect(() => () => { mtEnvironmentReady = false; dispose?.() })
    })
  }
  const seen = new Set()
  // Cordis binds a fresh context proxy on each lookup. Listen to actual
  // service replacement instead of comparing those proxies by identity.
  ctx.on('internal/service', key => {
    if (['llm', 'attachments', 'commands', 'credentials', 'permissionPresets',
      'planMode', 'sessionPersistence', 'sessionFeedback', 'sessionTelemetry', 'sessionQuery'].includes(key)) issued = undefined
  })

  function live(sessionId) {
    const header = agent?.session.header
    check(!lifetime.signal.aborted && !!agent && ctx.agents.get(sessionId) === agent
      && ctx.agents.roots().includes(agent) && header.id === sessionId
      && header.version === 4 && !header.parentSession && !header.origin
      && header.isSeeded === false && resolve(header.cwd) === cwd)
  }
  function idle(sessionId) {
    live(sessionId)
    check(agent.phase.kind === 'idle')
  }
  async function snapshot(sessionId, verify = idle) {
    verify(sessionId)
    const { selected, exact, catalog, directory, official, credentialSource } = await readSelection(ctx, agent, provider)
    verify(sessionId)
    check(resolve(directory) === cwd)
    const models = catalog.filter(m => m.provider === provider).map(m => m.id)
    const efforts = exact.reasoning?.efforts.map(e => e.id) ?? []
    const commands = Object.keys(definitions).filter(key =>
      ctx.commands.find(agent, key)?.definitionId === definitions[key])
    const store = ctx.get('attachments')
    const images = official && exact.inputModalities?.includes('image') === true
      && catalog.some(m => m.provider === provider && m.id === exact.id
        && m.inputModalities?.includes('image') === true)
      && typeof store?.saveImages === 'function' && typeof store.readImage === 'function'
    const facts = {
      sessionId, cwd: directory, created: agent.session.header.createdAt,
      provider, model: selected.model, effort: selected.reasoningEffort,
      models, efforts, commands, official, credentialSource, images, permission: permission(ctx, agent),
      plan: ctx.get('planMode')?.get(agent).active,
    }
    const handlers = commands.map(key => ctx.commands.find(agent, key))
    if (!issued || JSON.stringify(issued.facts) !== JSON.stringify(facts)
        || handlers.some((h, i) => h !== issued.handlers[i])) {
      issued = { facts, handlers, scope: randomUUID() }
    }
    // The log advances during ordinary turns. Its position invalidates only
    // a pending feedback consent, never another control or file selection.
    const feedback = official && commands.includes('feedback') ? feedbackPreview(ctx, agent.session) : undefined
    return { ...facts, scope: issued.scope, feedback, archive: archiveOffset(archiveSdk, ctx, agent) }
  }

  // The command changes mode and steers the user message itself. Never
  // follow it with a second prompt, even if the journal receipt is missing.
  async function planTask({ id, sessionId, task, scope }, before) {
    check(before.official && before.permission && before.plan === false && quiescent(ctx, agent)
      && before.commands.includes('plan') && issued?.scope === scope
      && ctx.commands.find(agent, 'plan') === issued.handlers[before.commands.indexOf('plan')]
      && typeof task === 'string' && task !== '' && task === task.trim()
      && Buffer.byteLength(task) <= 16384 && !/[\p{Cc}]/u.test(task)
      && !/^(?:[-/]|(?:on|off|status|cancel|exit)(?:\s|$))/i.test(task))
    const receipt = Promise.withResolvers()
    const unsubscribe = ctx.on('session/event', (session, event) => {
      if (session !== agent.session) return
      if (event.type === 'turn/end') receipt.resolve(null)
      if (event.type !== 'user/message' || event.data.source?.kind !== 'user') return
      const { id, content } = event.data
      const matched = typeof id === 'string' && id && Array.isArray(content) && content.length === 1
        && content[0].type === 'text' && content[0].text === task && ctx.get('planMode')?.get(agent).active
      receipt.resolve(matched ? id : null)
    })
    const timer = setTimeout(() => receipt.resolve(null), 10000)
    try {
      const execution = await ctx.commands.execute(agent, '/plan ' + task, [], lifetime.signal)
      const messageId = execution?.commandId && execution.result.kind === 'success' ? await receipt.promise : null
      await ctx.sessionPersistence.flush()
      // The new turn can be running by the time its receipt arrives.
      const state = await snapshot(sessionId, live)
      return { id, state, messageId, status: messageId && state.plan ? 'applied' : 'unknown' }
    } finally {
      clearTimeout(timer)
      unsubscribe()
    }
  }

  async function operation(p) {
    const { sessionId, scope, id, option, value } = p
    if (option === 'stop') {
      // Same synchronous cancellation as the native session controller.
      // Recheck the open turn at the point of dispatch: the previous one
      // may already have yielded to a queued message or another goal round.
      const boundary = ctx.agents.turnBoundaryOf(agent.session)
      check(issued?.scope === scope && typeof id === 'string' && id && !seen.has(id)
        && agent.phase.kind === 'running' && Number.isSafeInteger(p.turn) && p.turn > 0
        && boundary.openTurnStartSeq != null && boundary.lastTurn === p.turn)
      seen.add(id)
      agent.cancel({ kind: 'user' }, { keepInbox: true })
      return { id, turn: p.turn, status: 'accepted' }
    }
    if (option === 'goal') {
      // A pause must also work while the round driver is busy.
      const before = p.action === 'pause' ? issued?.facts : await snapshot(sessionId)
      check(mutateGoal && before?.official && before.permission && before.commands.includes('goal')
        && issued.scope === scope && id && !seen.has(id))
      seen.add(id)
      return await mutateGoal(p)
    }
    const before = await snapshot(sessionId)
    check(before.scope === scope && typeof id === 'string' && id.length > 0 && !seen.has(id))
    seen.add(id)
    if (option === 'plan' && p.task !== undefined) {
      check(value === 'plan-on')
      return await planTask(p, before)
    }
    if (option === 'skill') {
      check(before.official && before.permission)
      const messageId = await invokeSkill({ name: p.name, ticket: p.ticket, text: p.text })
      if (messageId === null) return { id, status: 'unknown' }
      return { id, status: messageId ? 'accepted' : 'rejected', messageId }
    }
    if (option === 'materials') {
      check(before.official && Array.isArray(p.contentBlocks) && p.contentBlocks.length > 0
        && p.contentBlocks.every(b => b.type === 'text' && typeof b.text === 'string'
          || b.type === 'image' && before.images && typeof b.data === 'string'))
      return server.handleRequest('session/prompt', { sessionId, contentBlocks: p.contentBlocks })
    }
    let status = 'applied'
    if (option === 'archive') {
      try {
        return { id, status: await stageArchive(archiveSdk, ctx, agent, p.offset, p.folder, lifetime.signal)
          ? 'staged' : 'rejected' }
      } catch {
        return { id, status: 'failed' }
      }
    }
    if (option === 'feedback') {
      const preview = feedbackPreview(ctx, agent.session)
      if (!before.feedback || !preview || p.feedback?.includeHistory !== preview.includeHistory
          || p.feedback?.offset !== preview.offset || issued?.scope !== scope
          || ctx.commands.find(agent, 'feedback') !== issued.handlers[before.commands.indexOf('feedback')]
          || (p.category !== undefined && !categories.includes(p.category))
          || typeof value !== 'string' || (!p.category && !value.trim()) || value.includes('\0')
          || Buffer.byteLength(value) > 16384) {
        return { id, status: 'rejected', state: before }
      }
      // record() appends synchronously. It gives no delivery receipt.
      const receipt = await ctx.get('sessionFeedback').record({ sessionId, text: value, category: p.category })
      const event = agent.session.eventAt(preview.offset)
      status = receipt?.ok === true && receipt.value?.recorded === true
        && event?.type === 'feedback/record' && (event.data?.text ?? '') === value.trim()
        && event.data?.category === p.category ? 'recorded' : 'unknown'
    } else if (option === 'model' || option === 'effort') {
      const chosen = { ...agent.model.current() }
      if (option === 'model') {
        check(before.models.includes(value))
        chosen.model = value
      } else {
        check(before.efforts.includes(value))
        chosen.reasoningEffort = value
      }
      const resolved = await ctx.get('llm').resolveCallConfig(chosen)
      check(resolved.model === chosen.model && resolved.provider === provider
        && (option !== 'effort' || resolved.reasoningEffort === value)
        && (await snapshot(sessionId)).scope === scope)
      agent.model.select(chosen)
    } else {
      check(before.commands.includes(option))
      const lines = { compact: '/compact', plan: before.plan ? '/plan off' : '/plan' }
      if (option === 'plan') {
        check(before.official && before.permission && typeof before.plan === 'boolean'
          && value === (before.plan ? 'plan-off' : 'plan-on'))
      }
      if (option === 'permission') {
        check(before.permission && (value === 'read-only' || value === 'workspace-write' || value === 'danger-full-access'))
        const preset = ctx.get('permissionPresets').resolve(value)
        const expectedApproval = value === 'danger-full-access' ? 'never' : 'ask'
        check(preset.sandbox === value && preset.approval === expectedApproval)
        lines.permission = '/permission ' + value
      }
      check(Object.hasOwn(lines, option) && ctx.commands.find(agent, option)
        === issued.handlers[before.commands.indexOf(option)])
      const execution = await ctx.commands.execute(agent, lines[option], [], lifetime.signal)
      check(execution?.commandId)
      if (execution.result.kind !== 'success') status = 'failed'
      else if (option === 'compact' && !Number.isSafeInteger(execution.result.sourceEventSeq)) {
        status = execution.result.text === 'No compactable history yet.' ? 'empty' : 'unknown'
      }
    }
    await ctx.sessionPersistence.flush()
    return { id, status, state: await snapshot(sessionId) }
  }

  wire.onRequest(async (method, p = {}) => {
    if (method === 'shutdown') {
      if (agent && ctx.agents.get(agent.session.header.id) === agent) {
        ctx.get('goals')?.disarm(agent)
      }
      mtDispose?.()
      mtDispose = undefined
      lifetime.abort()
      const result = await server.handleRequest(method, p)
      setImmediate(async () => {
        await wire.flush()
        await ctx.root.fiber.dispose()
        process.exit(0)
      })
      return result
    }
    check(!locked && !lifetime.signal.aborted)
    locked = true
    try {
      if (method === 'initialize') {
        check(!cwd && isSupportedProvider(p.provider) && p.approvalRequests === true
          && p.capabilities?.userQuestions === true)
        provider = p.provider
        await ctx.loader.await()
        const result = await server.handleRequest(method, p)
        cwd = resolve(p.cwd)
        return { ...result, matouComposer: 1 }
      }
      const { sessionId } = p
      if (method === 'matou/open') {
        check(cwd && !agent && /^matou-[0-9a-f]{32}$/.test(sessionId))
        const resume = ctx.get('matouResume')
        if (p.created !== undefined) {
          check(resume && await route(ctx, provider))
          resume.expect({ sessionId, cwd, created: p.created })
          await server.handleRequest('session/resume', { sessionId })
          check(resume.verified())
        } else {
          check(!resume)
          // Public SDK entry point creates the root without queuing a prompt.
          await server.handleRequest('session/working-directory/get', { sessionId })
        }
        agent = ctx.agents.get(sessionId)
        idle(sessionId)
        if (mtInstructions && !mtDispose) {
          mtDispose = attachMtInstructions(agent, mtInstructions, () => !lifetime.signal.aborted && mtEnvironmentReady)
        }
        const previousGoal = resume?.savedGoal()
        if (previousGoal) {
          // The durable phase is not continuation authority. The official
          // driver starts disarmed after replay. Verify before enabling input.
          const current = ctx.get('goals')?.disarm(agent)
          check(current?.id === previousGoal.id && current.revision === previousGoal.revision
            && current.activation === 'disarmed')
        }
        if (!resume) agent.model.select(agent.model.current())
        await ctx.sessionPersistence.flush()
        const state = await snapshot(sessionId)
        if (state.official && state.permission && state.commands.includes('goal')) {
          mutateGoal = attachGoals(ctx, agent, wire, lifetime.signal, definitions.goal, live)
        }
        invokeSkill = attachSkills(ctx, agent, wire, lifetime.signal, {
          isSkillName, isUserInvocable, renderSkillContent, createUserMessage,
        })
        return state
      }
      live(sessionId)
      if (method === 'matou/skill-preview') {
        idle(sessionId)
        const body = await invokeSkill({ name: p.name, ticket: p.ticket, preview: true })
        check(typeof body === 'string')
        return { sessionId, ticket: p.ticket, body }
      }
      if (method === 'matou/status') return await snapshot(sessionId)
      if (method === 'matou/detach') {
        idle(sessionId)
        check(quiescent(ctx, agent))
        await ctx.sessionPersistence.flush()
        const state = await snapshot(sessionId)
        check(quiescent(ctx, agent) && state.official && ['env', 'file', 'managed'].includes(state.credentialSource) && state.permission)
        return state
      }
      if (method === 'matou/operate') return await operation(p)
      check(['session/prompt', 'session/wait'].includes(method))
      return await server.handleRequest(method, p)
    } finally {
      locked = false
    }
  })
  ctx.effect(() => {
    wire.start()
    return async () => {
      lifetime.abort()
      await server.shutdown()
      wire.close()
    }
  }, 'jsonrpc.serve')
}
