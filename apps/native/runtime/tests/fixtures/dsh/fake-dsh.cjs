const readline = require('node:readline')

const mode = process.env.MATOU_DSH_FIXTURE_MODE || ''
const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })

function send(frame) {
  process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', ...frame })}\n`)
}

if (mode === 'partial') {
  process.stdout.write('{"jsonrpc":"2.0","id":1,"result"')
  setTimeout(() => process.exit(0), 20)
}

input.on('line', (line) => {
  const request = JSON.parse(line)
  if (request.method === 'initialize') {
    if (mode === 'missing-server-info') {
      send({ id: request.id, result: {} })
      return
    }
    send({ id: request.id, result: { serverInfo: { name: 'fixture-dsh-sdk', version: '0.0.1' } } })
    return
  }
  if (request.method === 'session/resume') {
    send({ id: request.id, result: {} })
    return
  }
  if (request.method === 'session/prompt') {
    send({ id: request.id, result: { messageId: 'fixture-message-1' } })
    return
  }
  if (request.method === 'shutdown') {
    send({ id: request.id, result: {} })
    setTimeout(() => process.exit(0), 5)
  }
})
