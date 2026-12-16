// Run only via image-probe.sh. Real SDK request handler and attachment store,
// synthetic session, route resolver and followup sink. No account or model.
import assert from 'node:assert/strict'
import {createRequire} from 'node:module'
const load = createRequire(process.argv[2] + '/package.json')
const component = name => load('@deepseek-ai/dsh-' + name)
assert.equal(load('./package.json').version, '0.2.2-rc.1')
const {Context} = load('@deepseek-ai/cordis')
const {HarnessSdkJsonRpcServer} = component('sdk-jsonrpc-server')
const {LocalAttachmentStore} = component('attachment-local')
const data = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='
const blocks = [{type:'text',text:'before'}, {type:'image',data,mimeType:'image/png'}, {type:'text',text:'after'}]
let handshake
for (const enabled of [false, true]) {
  const ctx = new Context()
  const received = []
  const agent = {id:'fixture', followup: message => received.push(message)}
  ctx.provide('agents', new Map([[agent.id, agent]]))
  ctx.provide('llm', {listProviders:()=>[{id:'P'}], resolveCallConfig: c=>c})
  const server = new HarnessSdkJsonRpcServer(ctx, {})
  server.sessions.set('s', {handle:{agent}})
  const store = enabled && new LocalAttachmentStore(ctx, {dshHome:process.cwd()})
  if (enabled && !ctx.get('attachments')) ctx.provide('attachments', store)
  assert.equal(Boolean(ctx.get('attachments')), enabled)
  const init = await server.handleRequest('initialize', {
    cwd:process.cwd(),provider:'P',model:'M',approvalRequests:true,capabilities:{userQuestions:true}
  })
  assert.deepEqual(init, {serverInfo:{name:'deepseek-harness-sdk-runtime',version:'0.0.1'}})
  handshake ??= init
  assert.deepEqual(init, handshake)
  const prompt = contentBlocks => server.handleRequest('session/prompt', {sessionId:'s',contentBlocks})
  if (!enabled) {
    await assert.rejects(prompt(blocks), /requires an attachment store/)
    assert.equal(received.length, 0)
    console.log(init, 'no store: rejected, zero followups')
    continue
  }
  await assert.rejects(prompt([{...blocks[1],data:'!'}]))
  assert.equal(received.length, 0)
  const receipt = await prompt(blocks)
  assert.equal(received.length, 1)
  const [msg] = received
  assert.ok(receipt.messageId && receipt.messageId === msg.id)
  const [before, image, after] = msg.content
  assert.deepEqual([before, after], [blocks[0],blocks[2]])
  assert.equal(image.type,'image')
  assert.ok(image.attachment && !('data' in image))
  const saved = await store.readImage(image.attachment)
  assert.deepEqual([saved.ref.mediaType,saved.ref.width,saved.ref.height],['image/webp',1,1])
  assert.equal(Buffer.from(saved.data).toString('ascii',8,12),'WEBP')
  console.log(init, 'bad data rejected, one ordered prompt, matching messageId, PNG normalized to WebP and read back', store.imageLimits)
}
