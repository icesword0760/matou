import { resolve } from 'node:path'

const provider = 'deepseek-official'
// The adapter can use a managed credential or a custom endpoint. Never read
// a credential value. Only attest the route the parent process can verify.
export async function route(ctx) {
  const llm = ctx.get('llm')
  const owners = llm.listConfigurableProviders().filter(p => p.provider === provider)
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
  if (mode !== 'read-only' && mode !== 'workspace-write') return null
  const preset = presets.resolve(mode)
  return preset.sandbox === mode && preset.approval === 'ask'
    && ctx.get('approval')?.effectivePolicy(agent.session) === 'ask' ? mode : null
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

export async function readSelection(ctx, agent) {
  const current = agent.model.current()
  if (current?.provider !== provider) throw new Error('Unexpected model provider')
  const llm = ctx.get('llm')
  const [selected, exact, catalog, directory, official] = await Promise.all([
    llm.resolveCallConfig(current), llm.resolveModelInfo(provider, current.model),
    llm.listModels(provider), ctx.workingDirectory.ensure(agent), route(ctx),
  ])
  if (resolve(directory) !== resolve(agent.session.header.cwd)
      || exact.provider !== provider || exact.id !== current.model
      || selected.provider !== provider || selected.model !== current.model
      || JSON.stringify(agent.model.current()) !== JSON.stringify(current)) {
    throw new Error('Session settings changed')
  }
  return { selected, exact, catalog, directory, official: !!official, credentialSource: official || null }
}
