// The SDK owns the session lineage, log format and attachment resolver.
// Only the desktop sees the destination selected in the native file dialog.
import { createWriteStream } from 'node:fs'
import { lstat } from 'node:fs/promises'
import { basename, join } from 'node:path'
import { pipeline } from 'node:stream/promises'

export function archiveOffset(sdk, ctx, agent) {
  if (!sdk?.sessionLogExportDeps || !sdk.streamSessionLogZip || !sdk.readSessionLogText
      || !sdk.flushLiveSessionLog || !Number.isSafeInteger(agent.session.seq)) return
  const deps = sdk.sessionLogExportDeps(ctx)
  if (typeof deps.sessionQuery?.traceSession === 'function'
      && typeof deps.sessionPersistence?.open === 'function'
      && typeof deps.attachments?.readImage === 'function'
      && typeof deps.attachments.readFileStream === 'function'
      && deps.sessions?.get(agent.session.id) === agent.session) return agent.session.seq
}

export async function stageArchive(sdk, ctx, agent, offset, folder, lifetime) {
  const current = () => agent.phase.kind === 'idle' && archiveOffset(sdk, ctx, agent) === offset
  if (!Number.isSafeInteger(offset) || !current() || typeof folder !== 'string'
      || !/^matou-export-[A-Za-z0-9]{24}$/.test(basename(folder))) return false
  const signal = AbortSignal.any([lifetime, AbortSignal.timeout(110_000)])
  const deps = sdk.sessionLogExportDeps(ctx)
  const id = agent.session.id
  if (!(await lstat(folder)).isDirectory()) return false
  await sdk.flushLiveSessionLog(deps, id, signal)
  const log = await sdk.readSessionLogText(deps.sessionPersistence, id, signal)
  if (!log || !current()) return false
  const header = JSON.parse(log.slice(0, log.indexOf('\n')))
  if (header.id !== id || header.createdAt !== agent.session.header.createdAt || header.version !== 4) return false
  const stream = sdk.streamSessionLogZip(deps, log, id, true, sdk.DEFAULT_SESSION_LOG_COMPRESSION_LEVEL, signal)
  const out = createWriteStream(join(folder, 'session.zip'), { flags: 'wx', mode: 0o600 })
  await pipeline(stream, out, { signal })
  return out.bytesWritten > 0 && current()
}
