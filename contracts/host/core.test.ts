// SPDX-License-Identifier: MIT

import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { test, type TestContext } from 'node:test'
import { decode } from './host.ts'

assert(process.env.PSYCHE_BIN, 'Set PSYCHE_BIN to the built psyche executable')
const psyche = resolve(process.env.PSYCHE_BIN)
const example = resolve(import.meta.dirname, '../../crates/contract/example')

function sandbox(t: TestContext) {
  const cleanup = new AsyncDisposableStack()
  t.after(() => cleanup.disposeAsync())
  const home = mkdtempSync(join(tmpdir(), 'psyche-host-'))
  cleanup.defer(() => rmSync(home, { recursive: true, force: true }))
  const cwd = join(home, 'work')
  mkdirSync(cwd)
  const env = {
    HOME: home,
    TMPDIR: home,
    PSYCHE_HOME: join(home, 'state'),
    PSYCHE_ENGINES: 'none',
    PSYCHE_MODEL: 'test',
    PSYCHE_FORMAT: 'openai-responses',
    ICARUS_API_KEY: 'loopback-only',
  }
  return { cwd, env, cleanup }
}

function validate(direction: 'request' | 'event', frame: unknown) {
  const result = decode(direction, frame)
  assert(!['invalid', 'incompatible'].includes(result), `${result} ${direction} ${JSON.stringify(frame)}`)
}

for (const product of ['bundled', 'external']) {
  test(`Psyche Core v1 with the ${product} product`, { timeout: 15_000 }, async t => {
    const { cwd, env, cleanup } = sandbox(t)
    // Hold the model call open until the host stops the run.
    const gateway = cleanup.use(createServer(request => request.resume()))
    cleanup.defer(() => gateway.closeAllConnections())
    gateway.listen(0, '127.0.0.1')
    await once(gateway, 'listening')
    const address = gateway.address()
    assert(address && typeof address === 'object')
    const modelRequest = once(gateway, 'request')

    const core = spawn(psyche, ['rpc', '--session', 'example'], {
      cwd,
      env: {
        ...env,
        ICARUS_BASE_URL: `http://127.0.0.1:${address.port}`,
        ...(product === 'external' && { PSYCHE_PRODUCT: example, PSYCHE_AGENT: 'mara' }),
      },
    })
    await once(core, 'spawn')
    core.stderr.pipe(process.stderr)
    const closed = once(core, 'close')
    cleanup.defer(async () => {
      core.kill('SIGKILL')
      await closed
    })

    const lines = createInterface({ input: core.stdout })[Symbol.asyncIterator]()
    function send(frame: object) {
      validate('request', frame)
      core.stdin.write(JSON.stringify(frame) + '\n')
    }
    async function expect(expected: object) {
      for (;;) {
        const line = await lines.next()
        assert(!line.done, `EOF waiting for ${JSON.stringify(expected)}`)
        const event = JSON.parse(line.value)
        if (event.type === 'usage') continue
        validate('event', event)
        assert.partialDeepStrictEqual(event, expected)
        return event
      }
    }

    await expect({ type: 'ready', version: 1, session: 'example', resumed: false })
    send({ type: 'status', id: 1 })
    await expect({ type: 'status', id: 1, run: null })

    send({ type: 'prompt', id: 2, text: 'Read the guide.' })
    const { run } = await expect({ type: 'accepted', id: 2 })
    await modelRequest
    const words = { type: 'words', run, when: 'follow', text: 'Summarize it.' }
    send({ ...words, id: 3 })
    await expect({ type: 'accepted', id: 3, run })

    send({ type: 'stop', id: 4, run })
    await expect({ type: 'stopped', run })
    send({ ...words, id: 5 })
    await expect({ type: 'error', id: 5, run: null, code: 'invalid' })
    core.stdin.end()
    assert.deepEqual(await closed, [130, null]) // Confirmed stop.
  })
}

test('an incompatible product is refused before ready', t => {
  const { cwd, env } = sandbox(t)
  const product = join(env.HOME, 'product')
  cpSync(example, product, { recursive: true })
  writeFileSync(join(product, 'product.yaml'), 'format: unstable-1\nname: Harbor\nmade_for: 999.0.0\n')
  const result = spawnSync(psyche, ['rpc'], {
    cwd, encoding: 'utf8', timeout: 5_000, killSignal: 'SIGKILL',
    env: { ...env, ICARUS_BASE_URL: 'http://127.0.0.1:1', PSYCHE_PRODUCT: product },
  })
  assert.ifError(result.error)
  assert.equal(result.stdout, '')
  assert.equal(result.status, 3)
  assert.match(result.stderr, /incompatible|made_for/i)
})
