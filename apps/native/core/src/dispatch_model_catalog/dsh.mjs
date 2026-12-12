// Mounted instead of DSH's headless task runner. No prompt, session or completion.
export function apply(ctx) {
  discover(ctx).then(() => ctx.get('appExit')(0), () => ctx.get('appExit')(1))
}

async function list(llm, provider) {
  const models = await llm.listModels(provider)
  return Promise.all(models.map(async ({ id, name }) => {
    const info = await llm.resolveModelInfo(provider, id)
    const efforts = info.reasoning?.efforts.map(e => e.id) ?? []
    return { provider, id, name, efforts }
  }))
}

async function discover(ctx) {
  // Wait for DSH's credential store before asking adapters for their catalogs.
  await ctx.get('loader').await()
  // A slow remote catalog must not hide providers with local model metadata.
  const deadline = new Promise(resolve => setTimeout(() => resolve([]), 3500).unref())
  const groups = await Promise.all(ctx.llm.listProviders().map(({ id }) =>
    Promise.race([list(ctx.llm, id), deadline]).catch(() => [])
  ))
  console.log('MATOU_MODELS=' + JSON.stringify(groups.flat()))
}
