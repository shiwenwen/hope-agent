import assert from 'node:assert/strict'
import { spawn, execFileSync } from 'node:child_process'
import { once } from 'node:events'
import { readFile, writeFile, mkdtemp, rm } from 'node:fs/promises'
import http from 'node:http'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'

assert.equal(process.env.RUNNER_ENVIRONMENT, 'github-hosted')
const executable = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
const profile = await mkdtemp(join(process.env.RUNNER_TEMP, 'm4-cdp-profile-'))
const page = http.createServer((_req, res) => {
  res.setHeader('Content-Type', 'text/html')
  res.end('<!doctype html><title>M4 synthetic screenshot</title><body style="background:lightblue">M4 loopback</body>')
})
page.listen(0, '127.0.0.1')
await once(page, 'listening')

const chrome = spawn(executable, [
  '--headless=new', '--window-size=800,600',
  '--remote-debugging-port=0', '--remote-debugging-address=127.0.0.1',
  '--user-data-dir=' + profile, '--no-first-run', '--no-default-browser-check',
  '--disable-background-networking', '--disable-component-update', '--disable-sync',
  '--disable-quic', '--no-proxy-server',
  '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
  'about:blank',
], { stdio: ['ignore', 'ignore', 'inherit'] })
const closed = once(chrome, 'exit')
let socket
try {
  let target
  let version
  for (let attempt = 0; attempt < 120 && !target; attempt++) {
    assert.equal(chrome.exitCode, null, 'managed Chrome exited before CDP became ready')
    try {
      const [port] = (await readFile(join(profile, 'DevToolsActivePort'), 'utf8')).split('\n')
      assert.match(port, /^\d+$/)
      const address = 'http://127.0.0.1:' + port
      const request = path => fetch(address + path, { signal: AbortSignal.timeout(700) })
      version = await (await request('/json/version')).json()
      target = (await (await request('/json/list')).json()).find(tab => tab.type === 'page' && tab.url === 'about:blank')
    } catch (error) {
      if (attempt === 119) throw error
    }
    if (!target) await delay(150)
  }
  assert.ok(target, 'fresh page target did not appear in CDP')
  const destination = new URL(target.webSocketDebuggerUrl)
  assert.equal(destination.hostname, '127.0.0.1')
  socket = new WebSocket(destination)
  await once(socket, 'open', { signal: AbortSignal.timeout(3000) })
  let id = 0
  function cdp(method, params = {}) {
    const current = ++id
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        socket.removeEventListener('message', onMessage)
        reject(new Error(method + ' timed out'))
      }, 5000)
      function onMessage(event) {
        const reply = JSON.parse(event.data)
        if (reply.id !== current) return
        socket.removeEventListener('message', onMessage)
        clearTimeout(timeout)
        if (reply.error) reject(new Error(JSON.stringify(reply.error)))
        else resolve(reply.result)
      }
      socket.addEventListener('message', onMessage)
      socket.send(JSON.stringify({ id: current, method, params }))
    })
  }
  await cdp('Page.enable')
  const navigation = await cdp('Page.navigate', { url: 'http://127.0.0.1:' + page.address().port })
  assert.ok(!navigation.errorText, 'loopback navigation failed: ' + navigation.errorText)
  let observed
  for (let i = 0; i < 40 && observed !== 'M4 loopback'; i++) {
    const result = await cdp('Runtime.evaluate', {
      expression: 'document.body?.innerText', returnByValue: true,
    })
    observed = result.result.value
    if (observed !== 'M4 loopback') await delay(100)
  }
  assert.equal(observed, 'M4 loopback')
  const capture = await cdp('Page.captureScreenshot', { format: 'png' })
  const png = Buffer.from(capture.data, 'base64')
  assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a')
  assert.equal(png.subarray(12, 16).toString(), 'IHDR')
  assert.ok(png.readUInt32BE(16) > 0 && png.readUInt32BE(20) > 0 && png.length > 1024)
  const argv = execFileSync('/bin/ps', ['-p', String(chrome.pid), '-o', 'args='], { encoding: 'utf8' })
  assert.ok(argv.includes(profile))
  assert.doesNotMatch(argv, /--(?:no-sandbox|disable-gpu-sandbox|disable-setuid-sandbox)\b/)
  await writeFile(join(process.env.RUNNER_TEMP, 'm4-chrome-preflight.png'), png)
  console.log('CHROME_M4_PREFLIGHT=' + JSON.stringify({
    chrome: version.Browser, protocol: version['Protocol-Version'],
    width: png.readUInt32BE(16), height: png.readUInt32BE(20), bytes: png.length,
    sandboxFlags: 'default', loopbackDocumentRendered: true,
  }))
} finally {
  socket?.close()
  page.close()
  chrome.kill('SIGTERM')
  try {
    await Promise.race([closed, delay(5000, { ref: false }).then(() => { throw new Error('Chrome teardown timed out') })])
  } catch (error) {
    chrome.kill('SIGKILL')
    await closed
    throw error
  } finally {
    const processes = () => execFileSync('/bin/ps', ['-axo', 'args='], { encoding: 'utf8' })
    for (let i = 0; i < 20 && processes().includes(profile); i++) await delay(200)
    assert.ok(!processes().includes(profile), 'owned Chrome profile process survived')
    await rm(profile, { recursive: true, force: true })
  }
  console.log('CHROME_M4_TEARDOWN=owned profile exited and removed')
}
