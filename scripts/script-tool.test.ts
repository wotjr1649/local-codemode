// The body of the Claude Code plugin's script tool, against a fake app and a fake Gateway.
// Run: node --test scripts/script-tool.test.ts
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { Gateway, register, type App } from '../plugins/local-codemode/hooks/register.ts'

type Sent = { run: number; [key: string]: unknown }

// A Gateway process: the test reads what was sent to it and writes its output in pieces of any size.
function fake(calls: Partial<App> = {}) {
  const sent: Sent[] = []
  const waiting: ((piece: object) => void)[] = []
  const pieces: object[] = []
  const heard: (() => void)[] = []
  let opened = 0
  const app: App = {
    open: async () => ++opened,
    read: () =>
      new Promise((resolve) => {
        const piece = pieces.shift()
        if (piece) resolve(piece)
        else waiting.push(resolve)
      }),
    send: async (_, text) => {
      assert.ok(text.endsWith('\n'))
      sent.push(JSON.parse(text))
      heard.splice(0).forEach((wake) => wake())
    },
    tools: async () => [
      { name: 'Bash', description: 'b' },
      { name: 'REPL', description: '' },
      { name: 'mcp__local-codemode__run_script', description: '' },
      { name: 'mcp__plugin_local-codemode_codemode__run_code', description: '' },
      { name: 'mcp__a-b__c', description: 'c' },
    ],
    call: async () => ({ text: 'ok', result: { n: 1 } }),
    note: () => {},
    ...calls,
  }
  const emit = (piece: object) => {
    const wake = waiting.shift()
    if (wake) wake(piece)
    else pieces.push(piece)
  }
  return {
    app,
    opened: () => opened,
    write: (text: string) => emit({ stream: 'stdout', text }),
    exit: () => emit({ exit: { code: 1 } }),
    async until(count: number) {
      while (sent.length < count) await new Promise<void>((wake) => heard.push(wake))
      return sent[count - 1]
    },
  }
}

const line = (value: object) => JSON.stringify(value) + '\n'

test('a script calls the tools of the app and its output comes back', async () => {
  const made: unknown[] = []
  const gateway = new Gateway()
  const child = fake({
    call: async (tool, input) => {
      made.push([tool, input])
      if (tool === 'Bash') return { deny: 'refused by a rule', context: ['a hook said this'] }
      return { text: 'ok', result: { n: 1 } }
    },
  })
  const ran = gateway.run(child.app, 'text(1)', new AbortController().signal)
  assert.deepEqual(await child.until(1), {
    run: 1,
    source: 'text(1)',
    tools: [['Bash', 'b'], ['mcp__a-b__c', 'c']],
  })
  const both =
    line({ run: 1, call: 1, tool: 'mcp__a-b__c', input: { x: 'é' } }) +
    line({ run: 1, call: 2, tool: 'Bash', input: null })
  child.write(both.slice(0, 20))
  child.write(both.slice(20))
  await child.until(3)
  assert.deepEqual(made, [['mcp__a-b__c', { x: 'é' }], ['Bash', {}]])
  assert.deepEqual(await child.until(2), { run: 1, call: 1, value: { text: 'ok', result: { n: 1 } } })
  assert.deepEqual(await child.until(3), { run: 1, call: 2, error: 'refused by a rule' })
  child.write(line({ run: 1, done: [{ text: 'a' }, { image: 'data:image/png;base64,QQ==' }], error: null }))
  assert.deepEqual(await ran, {
    result: 'a',
    content: [
      { type: 'text', text: 'a' },
      { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'QQ==' } },
    ],
    context: ['a hook said this'],
  })
})

test('two scripts share one process and each gets its own lines', async () => {
  const gateway = new Gateway()
  const child = fake()
  const signal = new AbortController().signal
  const first = gateway.run(child.app, '1', signal)
  const second = gateway.run(child.app, '2', signal)
  await child.until(2)
  child.write(line({ run: 2, done: [{ text: 'two' }] }) + '{"run":1,')
  assert.deepEqual(await second, { result: 'two' })
  child.write('"done":[],"error":"Error: x"}\n')
  assert.deepEqual(await first, { deny: 'Error: x' })
  assert.equal(child.opened(), 1)
})

test('a stop cuts the open calls, makes no new one and names what is not known', async () => {
  const cut: boolean[] = []
  const gateway = new Gateway()
  const child = fake({
    call: (_, __, signal) =>
      new Promise((resolve) => {
        signal.addEventListener('abort', () => {
          cut.push(true)
          resolve({ deny: 'cut' })
        })
      }),
  })
  const stop = new AbortController()
  const ran = gateway.run(child.app, '1', stop.signal)
  await child.until(1)
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  await new Promise((later) => setTimeout(later, 5))
  stop.abort()
  assert.deepEqual(await child.until(2), { run: 1, stop: true })
  child.write(line({ run: 1, call: 2, tool: 'Bash', input: {} }))
  child.write(line({ run: 1, done: [], stopped: true }))
  const { deny } = (await ran) as { deny: string }
  assert.match(deny, /^The script was stopped\.\nThese calls were open .*: Bash\.$/)
  assert.deepEqual(cut, [true], 'the second call was never made')
})

test('a call that its script no longer waits for is not made', async () => {
  const made: string[] = []
  const gateway = new Gateway()
  const child = fake({
    call: async (tool) => {
      made.push(tool)
      return { text: 'ok' }
    },
  })
  const ran = gateway.run(child.app, '1', new AbortController().signal)
  await child.until(1)
  const call = (call: number) => line({ run: 1, call, tool: 'Bash', input: {} })
  child.write(call(1) + line({ run: 1, drop: 1 }) + call(2) + line({ run: 1, done: [{ text: 'x' }] }))
  assert.deepEqual(await ran, { result: 'x' })
  assert.deepEqual(made, [])
})

test('an answer too large for one line fails its own call, and one that cannot be sent its own script', async () => {
  const gateway = new Gateway()
  const child = fake({ call: async (tool) => ({ text: tool === 'Bash' ? 'é'.repeat(2.2 * 1024 * 1024) : 'ok' }) })
  let isFull = false
  const app: App = {
    ...child.app,
    send: async (token, text) => {
      if (isFull && text.includes('"value"')) throw new Error('the pipe is full')
      return child.app.send(token, text)
    },
  }
  const signal = new AbortController().signal
  const first = gateway.run(app, '1', signal)
  const second = gateway.run(app, '2', signal)
  await child.until(2)
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  assert.match((await child.until(3)).error as string, /^The call finished, but its result is over 4 MiB/)
  isFull = true
  child.write(line({ run: 1, call: 2, tool: 'mcp__a-b__c', input: {} }))
  assert.deepEqual(await child.until(4), { run: 1, stop: true })
  const { deny } = (await first) as { deny: string }
  assert.match(deny, /^The answer of mcp__a-b__c did not reach the script .*The call finished\.$/)
  child.write(line({ run: 2, done: [{ text: 'two' }] }))
  assert.deepEqual(await second, { result: 'two' })
  assert.equal(child.opened(), 1)
})

test('a script too large to send starts nothing', async () => {
  const gateway = new Gateway()
  const child = fake()
  const signal = new AbortController().signal
  const tooLarge = async () => {
    const said = (await gateway.run(child.app, 'x'.repeat(5 * 1024 * 1024), signal)) as { deny: string }
    assert.match(said.deny, /4 MiB/)
  }
  await tooLarge()
  assert.equal(child.opened(), 0)
  const other = gateway.run(child.app, '2', signal)
  await child.until(1)
  await tooLarge()
  // The process stays the one of the session.
  const next = gateway.run(child.app, '4', signal)
  await child.until(2)
  child.write(line({ run: 2, done: [{ text: 'a' }] }) + line({ run: 4, done: [{ text: 'b' }] }))
  assert.deepEqual([await other, await next], [{ result: 'a' }, { result: 'b' }])
  assert.equal(child.opened(), 1)
})

test('a lost process ends its script, and the next script opens another', async () => {
  const gateway = new Gateway()
  const child = fake({ call: () => new Promise(() => {}) })
  const signal = new AbortController().signal
  const ran = gateway.run(child.app, '1', signal)
  await child.until(1)
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  child.exit()
  const { deny } = (await ran) as { deny: string }
  assert.match(deny, /Gateway ended.*\n.*may have taken effect.*Bash\.$/)
  // Two scripts at once: one new process for both.
  const again = gateway.run(child.app, '2', signal)
  const beside = gateway.run(child.app, '3', signal)
  await child.until(3)
  child.write(line({ run: 2, done: [] }) + line({ run: 3, done: [] }))
  for (const run of [again, beside]) assert.deepEqual(await run, { result: 'The script ended without output.' })
  assert.equal(child.opened(), 2)
})

test('a read that the app cuts at the end of its script leaves the process to the others', async () => {
  const gateway = new Gateway()
  const child = fake()
  const cuts: (() => void)[] = []
  const cuttable: App = {
    ...child.app,
    read: (token) =>
      Promise.race([child.app.read(token), new Promise<never>((_, reject) => cuts.push(() => reject(new Error('cut'))))]),
  }
  const signal = new AbortController().signal
  const first = gateway.run(cuttable, '1', signal)
  const second = gateway.run(child.app, '2', signal)
  await child.until(2)
  // The second script's read takes the line of the first, whose own read is still open when it ends.
  child.write('')
  child.write(line({ run: 1, done: [{ text: 'one' }] }))
  assert.deepEqual(await first, { result: 'one' })
  cuts.forEach((cut) => cut())
  child.write('')
  child.write(line({ run: 2, done: [{ text: 'two' }] }))
  assert.deepEqual(await second, { result: 'two' })
  assert.equal(child.opened(), 1)
})

test('a read that the app cuts with a stop leaves the process to the others', async () => {
  const gateway = new Gateway()
  const child = fake()
  const stop = new AbortController()
  const cuttable: App = {
    ...child.app,
    read: () => new Promise((_, reject) => stop.signal.addEventListener('abort', () => reject(new Error('cut')))),
  }
  const first = gateway.run(cuttable, '1', stop.signal)
  const second = gateway.run(child.app, '2', new AbortController().signal)
  await child.until(2)
  stop.abort()
  child.write(line({ run: 2, done: [{ text: 'two' }] }))
  assert.deepEqual(await second, { result: 'two' })
  assert.deepEqual(await first, { deny: 'The script was stopped.' })
  const third = gateway.run(child.app, '3', new AbortController().signal)
  await child.until(4)
  // A call of the stopped script is not made; the Gateway is told once more.
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }) + line({ run: 3, done: [{ text: 'three' }] }))
  assert.deepEqual(await child.until(5), { run: 1, stop: true })
  assert.deepEqual(await third, { result: 'three' })
  assert.equal(child.opened(), 1)
})

test('a script that cannot be sent leaves the process to the others, and alone makes the next one open another', async () => {
  const gateway = new Gateway()
  const child = fake()
  const signal = new AbortController().signal
  const broken: App = { ...child.app, send: () => Promise.reject(new Error('the pipe is closed')) }
  const first = gateway.run(child.app, '1', signal)
  await child.until(1)
  await assert.rejects(gateway.run(broken, '2', signal), /pipe is closed/)
  child.write(line({ run: 1, done: [{ text: 'one' }] }))
  assert.deepEqual(await first, { result: 'one' })
  assert.equal(child.opened(), 1)
  await assert.rejects(gateway.run(broken, '3', signal), /pipe is closed/)
  assert.equal(child.opened(), 1)
  const last = gateway.run(child.app, '4', signal)
  await child.until(2)
  child.write(line({ run: 4, done: [{ text: 'four' }] }))
  assert.deepEqual(await last, { result: 'four' })
  assert.equal(child.opened(), 2)
})

test('a process that does not start is tried again by the next script', async () => {
  const gateway = new Gateway()
  const signal = new AbortController().signal
  const none = fake({ open: () => Promise.reject(new Error('not installed')) })
  await assert.rejects(gateway.run(none.app, '1', signal), /not installed/)
  const child = fake()
  const ran = gateway.run(child.app, '1', signal)
  const { run } = await child.until(1)
  child.write(line({ run, done: [{ text: 'x' }] }))
  assert.deepEqual(await ran, { result: 'x' })
})

test('the tool is registered only while the own Code Mode is off', async () => {
  const hooks: Record<string, Function> = {}
  register(((name: string, ...rest: unknown[]) => {
    hooks[name] = rest.at(-1) as Function
  }) as never)
  for (const [tools, registered] of [[['Bash'], 1], [['REPL'], 0]] as const) {
    const specs: { name: string; inputSchema: object }[] = []
    const $ = {
      tool: { list: async () => tools.map((name) => ({ name })), register: async (spec: never) => specs.push(spec) },
      ui: { status: () => {} },
    }
    assert.equal(await hooks['session.start']($, 'e', async (e: unknown) => e), 'e')
    assert.equal(specs.length, registered)
  }
})
