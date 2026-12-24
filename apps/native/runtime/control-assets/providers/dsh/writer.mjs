import { resolve } from 'node:path'

const defaultProvider = 'deepseek-official'
const isManagedProvider = name => typeof name === 'string' && /^matou-[0-9a-f]{16}$/.test(name)

// The adapter can use a managed credential or a custom endpoint. Never read
// a credential value. Only attest the route the parent process can verify.
export async function route(ctx, expectedProvider = defaultProvider) {
  if (isManagedProvider(expectedProvider)) {
    const llm = ctx.get('llm')
    const owners = llm?.listConfigurableProviders?.().filter(p => p.provider === expectedProvider) ?? []
    if (owners.length > 1) return false
    const env = ctx.get('launchEnvironment')
    const envHasKey = typeof process.env.MATOU_DSH_ROUTE_KEY === 'string' && process.env.MATOU_DSH_ROUTE_KEY.length > 0
    const launchHasKey = env?.get?.('MATOU_DSH_ROUTE_KEY')?.value?.length > 0
    const credInfo = await ctx.get('credentials')?.describe?.('MATOU_DSH_ROUTE_KEY')
    return (envHasKey || launchHasKey || credInfo?.configured === true) ? 'managed' : null
  }
  if (expectedProvider !== defaultProvider) return false
  const llm = ctx.get('llm')
  const owners = llm.listConfigurableProviders().filter(p => p.provider === expectedProvider)
  if (owners.length !== 1 || owners[0].settingsNs !== 'llm-deepseek') return false
  const config = ctx.get('settings')?.describe({ redactSecrets: true })
    .find(entry => entry.ns === owners[0].settingsNs)?.value
  const env = ctx.get('launchEnvironment')
  if (!config || !env || config.apiKeyEnv !== 'DEEPSEEK_API_KEY') return false
  const url = config.baseURL ?? env.get('DEEPSEEK_BASE_URL')?.value
  if (url !== undefined && url !== 'https://api.deepseek.com/anthropic') return false
  const info = await ctx.get('credentials')?.describe('DEEPSEEK_API_KEY')
  return info?.configured === true && ['env', 'file'].includes(info.source) ? info.source : null
}

export function permission(ctx, agent) {
  const presets = ctx.get('permissionPresets')
  const mode = presets?.current(agent.session)
  if (mode !== 'read-only' && mode !== 'workspace-write' && mode !== 'danger-full-access') return null
  const preset = presets.resolve(mode)
  const expectedApproval = mode === 'danger-full-access' ? 'never' : 'ask'
  return preset.sandbox === mode && preset.approval === expectedApproval
    && ctx.get('approval')?.effectivePolicy(agent.session) === expectedApproval ? mode : null
}

// A handoff must exclude work owned by the native process, including work
// that never appeared as a pending question in the conversation UI.
export function quiescent(ctx, agent) {
  const id = agent.session.header.id
  const goals = ctx.get('goals')
  const jobs = ctx.get('jobs')?.list(id)
  const plan = ctx.get('planMode')?.get(agent)
  return ctx.agents.list().length === 1 && ctx.agents.get(id) === agent
    && ctx.agents.roots().includes(agent) && agent.phase.kind === 'idle'
    && agent.inbox.nextStep.length === 0 && agent.inbox.nextTurn.length === 0
    && goals && goals.get(agent)?.activation !== 'armed'
    && typeof plan?.active === 'boolean' && plan.pending === undefined
    && Array.isArray(jobs) && jobs.every(job => job.status !== 'running' && job.status !== 'stopping')
}

export async function readSelection(ctx, agent, expectedProvider = defaultProvider) {
  const current = agent.model.current()
  if (current?.provider !== expectedProvider) throw new Error('Unexpected model provider')
  const llm = ctx.get('llm')
  const [selected, exact, catalog, directory, official] = await Promise.all([
    llm.resolveCallConfig(current), llm.resolveModelInfo(expectedProvider, current.model),
    llm.listModels(expectedProvider), ctx.workingDirectory.ensure(agent), route(ctx, expectedProvider),
  ])
  if (resolve(directory) !== resolve(agent.session.header.cwd)
      || exact.provider !== expectedProvider || exact.id !== current.model
      || selected.provider !== expectedProvider || selected.model !== current.model
      || JSON.stringify(agent.model.current()) !== JSON.stringify(current)) {
    throw new Error('Session settings changed')
  }
  return { selected, exact, catalog, directory, official: !!official, credentialSource: official || null }
}
