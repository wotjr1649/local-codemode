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
    after: (ms, then) => {
      const timer = setTimeout(then, ms)
      return { cancel: () => clearTimeout(timer) }
    },
    submit: async () => true,
    offer: () => {},
    keepDirect: async () => {},
    isDirect: async () => false,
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
    sent: () => sent.length,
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

// The main conversation of an interactive session, in a turn.
function main(calls: Partial<App> = {}) {
  const gateway = new Gateway()
  const child = fake(calls)
  gateway.main = child.app
  gateway.turn(true)
  const signal = new AbortController().signal
  // As the hook ahead of the app's checks does: `hook` is what they make of an answer.
  let count = 0
  type Hook = (said: Said) => Said
  const give = async (answer: (call: string) => Promise<object>, hook: Hook = (said) => said) => {
    const call = String(++count)
    const said = hook((await answer(call)) as Said)
    gateway.heard(call, said)
    return said
  }
  const start = (source: string, seconds = 0.01, hook?: Hook) =>
    give((call) => gateway.run(child.app, source, signal, seconds, call), hook)
  const stop = (id: string, hook?: Hook) =>
    give((call) => gateway.take(child.app, { stop: id, source: gateway.find(id)?.source }, signal, call), hook)
  // Starts a script that goes on alone after an empty look, and gives its number.
  const leave = async (source: string, sent: number) => {
    const ran = start(source)
    const { run } = await child.until(sent)
    assert.deepEqual(await child.until(sent + 1), { run, look: true })
    child.write(line({ run, out: [] }))
    return numberOf(await ran)
  }
  const wait = async (id: string, seconds = 1, hook?: Hook) => {
    const script = await gateway.pick(child.app, id, seconds, signal)
    const asked = { wait: script?.id ?? id, source: script?.source }
    const said = await give((call) => gateway.take(child.app, asked, signal, call), hook)
    if (script) script.isTaken = false
    return said
  }
  return { gateway, child, signal, start, leave, wait, stop }
}

type Said = { result?: string; deny?: string }

const numberOf = (said: object) => /Script (\S+) still runs/.exec((said as Said).result ?? '')?.[1] ?? ''
const settled = () => new Promise((later) => setTimeout(later, 5))

test('a script that takes longer answers with its output so far, and wait gives the rest and then all of it', async () => {
  const { child, start, wait } = main()
  const long = start('long')
  const short = start('short')
  await child.until(2)
  child.write(line({ run: 2, done: [{ text: 'at once' }] }))
  assert.deepEqual(await short, { result: 'at once' })
  assert.deepEqual(await child.until(3), { run: 1, look: true })
  child.write(line({ run: 1, out: [{ text: 'one' }] }))
  const first = (await long) as Said
  const id = numberOf(first)
  assert.equal(first.result, `one\n[Script ${id} still runs. Take its result with wait.]`)
  // Another look gives only what is new.
  const look = wait(id, 0)
  assert.deepEqual(await child.until(4), { run: 1, look: true })
  child.write(line({ run: 1, out: [{ text: 'two' }] }))
  assert.match((await look).result ?? '', /^two\n\[Script \S+ still runs/)
  const end = wait(id)
  child.write(line({ run: 1, done: [{ text: 'three' }] }))
  assert.equal((await end).result, `three\n[Script ${id} has ended.]`)
  assert.equal((await wait(id)).result, `one\ntwo\nthree\n[Script ${id} has ended.]`)
})

test('wait for the next one gives each result once, and the others by number', async () => {
  const { child, leave, wait } = main()
  const ids = [await leave('a', 1), await leave('b', 3), await leave('c', 5)]
  assert.equal(new Set(ids).size, 3)
  // Two calls at once never take the same script.
  const both = [wait('next'), wait('next')]
  child.write(line({ run: 2, done: [{ text: 'b' }] }))
  child.write(line({ run: 3, done: [], error: 'Error: c' }))
  const [first, second] = await Promise.all(both)
  assert.match(first.result ?? '', new RegExp(`^b\\n\\[Script ${ids[1]} has ended\\. .*Still running: ${ids[0]}\\.\\]$`))
  assert.match(second.deny ?? '', new RegExp(`^Error: c\\n\\[Script ${ids[2]} has ended\\.`))
  // The time is over: nothing is shown and nothing is stopped.
  assert.deepEqual(await wait('next', 0.01), { result: `Still running: ${ids[0]}.` })
  child.write(line({ run: 1, done: [{ text: 'a' }] }))
  assert.match((await wait('next')).result ?? '', /^a\n/)
  const again = [ids[1], ids[2], ids[0]].join(', ')
  const none = `No script goes on alone, and every result was shown. To read one again: ${again}.`
  assert.deepEqual(await wait('next'), { result: none }, 'in the order of their ends')
})

test('stop ends one script and names its open calls, and its neighbour goes on', async () => {
  const { gateway, child, leave, wait, stop } = main({ call: () => new Promise(() => {}) })
  const [one, two] = [await leave('a', 1), await leave('b', 3)]
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  await settled()
  const late = await gateway.take(child.app, { stop: one, source: 'a' }, AbortSignal.abort())
  assert.deepEqual(late, { deny: 'Stopped before the answer.' }, 'a stop that was cut stops nothing')
  const stopped = stop(one)
  assert.deepEqual(await child.until(5), { run: 1, stop: true })
  // No new call leaves, and what the script put out before comes with the answer.
  const rest = line({ run: 1, out: [{ text: 'a' }] }) + line({ run: 1, done: [{ text: 'b' }], stopped: true })
  child.write(line({ run: 1, call: 2, tool: 'Bash', input: {} }) + rest)
  const { deny } = await stopped
  assert.match(deny ?? '', /^a\nb\nThe script was stopped\.\n.*may have taken effect.*: Bash\.\n\[Script /)
  child.write(line({ run: 2, done: [{ text: 'b' }] }))
  assert.match((await wait(two)).result ?? '', /^b\n/)
})

test('images of a script that was stopped come with the word that it was', async () => {
  const { child, leave, stop, wait } = main()
  const id = await leave('a', 1)
  const image = 'data:image/png;base64,AAAA'
  const stopped = stop(id)
  await child.until(3)
  child.write(line({ run: 1, out: [{ image }] }) + line({ run: 1, done: [], stopped: true }))
  for (const said of [await stopped, await wait(id)]) {
    const { result, content } = said as Said & { content: { type: string }[] }
    assert.match(result ?? '', /^The script was stopped\.\n\[Script \S+ has ended/)
    assert.deepEqual(content.map(({ type }) => type), ['text', 'image'])
  }
})

test('more images than one answer takes come with the next ones, also when they are read again', async () => {
  const { child, leave, wait } = main()
  const id = await leave('a', 1)
  const images = Array.from({ length: 16 }, (_, i) => ({ image: `data:image/png;base64,${String(i).padStart(4, 'A')}` }))
  child.write(line({ run: 1, done: [...images, { text: 'x'.repeat(45_000) }] }))
  type Shown = Said & { content?: { source?: { data: string } }[] }
  const last = async (which: string, hook?: (said: Said) => Said) => {
    const { result, content = [] } = (await wait(which, 1, hook)) as Shown
    return [content.filter(({ source }) => source).length, /there is more/.test(result ?? ''), result?.includes('xxx')]
  }
  assert.deepEqual(await last('next', () => ({ result: 'hidden' })), [0, false, false])
  for (let i = 0; i < 2; i++) {
    assert.deepEqual(await last(id), [15, true, false])
    assert.deepEqual(await last(id), [1, true, false])
    assert.deepEqual(await last(id), [0, false, true])
  }
  // Many short lines beside an image, each with its end.
  const many = await leave('b', 3)
  child.write(line({ run: 2, done: [images[0], ...Array(13_000).fill({ text: 'abc' })] }))
  let lines = 0
  for (let isMore = true; isMore; ) {
    const { result = '', content } = (await wait(many)) as Shown
    assert.ok(!content || result.length <= 50_000)
    lines += result.split('abc').length - 1
    isMore = /there is more/.test(result)
  }
  assert.equal(lines, 13_000)
  // An error and the numbers of many others come after the output.
  const failed = await leave('c', 5)
  for (let i = 0; i < 200; i++) await leave('d', 7 + 2 * i)
  const items = [images[0], { text: 'x'.repeat(29_990) }]
  child.write(line({ run: 3, done: items, error: 'e'.repeat(8_000) }))
  const { result = '', content } = (await wait(failed)) as Shown
  assert.ok(content && result.includes('eee') && result.length <= 50_000)
})

test('without the own text of its script an answer shows and stops nothing', async () => {
  const { gateway, child, signal, leave, wait } = main()
  const id = await leave('a', 1)
  for (const asked of [{ wait: id }, { wait: id, source: 'b' }, { stop: id }, { stop: id, source: 'b' }]) {
    const said = (await gateway.take(child.app, asked, signal)) as Said
    assert.match(said.deny ?? '', /nothing was started, shown or stopped/)
  }
  child.write(line({ run: 1, done: [{ text: 'a' }] }))
  assert.match((await wait(id)).result ?? '', /^a\n/)
  for (const other of ['1', 'old-1']) assert.match((await wait(other)).deny ?? '', /is not known here/)
})

test('calls of a script that goes on alone are made only while a turn runs', async () => {
  const made: string[] = []
  const { gateway, child, leave } = main({
    call: async (tool) => {
      made.push(tool)
      return { text: 'ok' }
    },
  })
  await leave('a', 1)
  gateway.turn(false)
  const call = (call: number) => line({ run: 1, call, tool: 'Bash', input: {} })
  child.write(call(1) + call(2))
  await settled()
  child.write(line({ run: 1, drop: 2 }))
  await settled()
  assert.deepEqual(made, [])
  gateway.turn(true)
  assert.deepEqual((await child.until(3)).call, 1)
  assert.deepEqual(made, ['Bash'], 'the dropped call was never made')
})

test("the user's stop of a turn ends the scripts of that conversation and no other", async () => {
  const made: string[] = []
  const { gateway, child, signal, leave, wait } = main({
    call: async (tool) => {
      made.push(tool)
      return { text: 'ok' }
    },
  })
  const id = await leave('a', 1)
  const agent = gateway.run(child.app, 'b', signal)
  await child.until(3)
  gateway.halt()
  assert.deepEqual(await child.until(4), { run: 1, stop: true })
  // One that came before the turn was reported as ended.
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  await settled()
  child.write(line({ run: 1, done: [], stopped: true }))
  await settled()
  gateway.turn(false, true)
  assert.deepEqual(made, [])
  child.write(line({ run: 2, done: [{ text: 'b' }] }))
  assert.deepEqual(await agent, { result: 'b' })
  gateway.turn(true)
  assert.match((await wait(id)).deny ?? '', /^The script was stopped\./)
})

test('a lost process ends the scripts that went on alone, and their numbers say so', async () => {
  const { child, leave, wait } = main({ call: () => new Promise(() => {}) })
  const id = await leave('a', 1)
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  await settled()
  child.exit()
  assert.match((await wait(id)).deny ?? '', /Gateway ended.*\n.*may have taken effect.*: Bash\./)
})

test('the end of the process is heard after all it wrote, whichever read is answered first', async () => {
  const { gateway, child, start } = main()
  const reads: ((piece: object) => void)[] = []
  const read = () => new Promise<object>((resolve) => reads.push(resolve))
  gateway.main = { ...child.app, read }
  const long = start('a')
  await child.until(2)
  child.write(line({ run: 1, out: [] }))
  const id = numberOf(await long)
  const waiting = gateway.pick({ ...child.app, read }, id, 1, new AbortController().signal)
  await settled()
  assert.equal(reads.length, 2)
  reads[1]({ exit: { code: 0 } })
  await settled()
  reads[0]({ stream: 'stdout', text: line({ run: 1, done: [{ text: 'last' }] }) })
  const script = await waiting
  assert.deepEqual([script?.items, script?.end?.error], [[{ text: 'last' }], ''])
})

test('a stop that cannot be sent is sent again, and its script has ended only when the Gateway says so', async () => {
  const { gateway, child, signal, leave, wait, stop } = main({
    call: () => new Promise(() => {}),
    after: (ms, then) => {
      const timer = setTimeout(then, Math.min(ms, 20))
      return { cancel: () => clearTimeout(timer) }
    },
  })
  const { send } = child.app
  const id = await leave('a', 1)
  const agent = gateway.run(child.app, 'b', signal)
  await child.until(3)
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  await settled()
  let isFull = true
  child.app.send = async (token, text) => {
    if (isFull) throw new Error('the pipe is full')
    return send(token, text)
  }
  const said = (await stop(id)).result ?? ''
  assert.match(said, /^No output yet\.\n.*may have taken effect.*: Bash\.\n\[Script \S+ was told to stop and has not ended/)
  gateway.halt()
  isFull = false
  assert.deepEqual(await child.until(4), { run: 1, stop: true })
  // What it put out before comes with its end, and its neighbour, a subagent's script, goes on.
  child.write(line({ run: 1, done: [{ text: 'rest' }], stopped: true }))
  assert.match((await wait(id)).deny ?? '', /^rest\nThe script was stopped\.\n.*: Bash\.\n\[Script \S+ has ended/)
  child.write(line({ run: 2, done: [{ text: 'b' }] }))
  assert.deepEqual(await agent, { result: 'b' })
  assert.equal(child.opened(), 1)
})

test('a script that the user stops before its first answer is told so until it ends', async () => {
  const { gateway, child } = main({ call: () => new Promise(() => {}) })
  const { send } = child.app
  const cut = new AbortController()
  const ran = gateway.run(child.app, 'a', cut.signal, 60)
  await child.until(1)
  child.write(line({ run: 1, call: 1, tool: 'Bash', input: {} }))
  await settled()
  child.app.send = () => Promise.reject(new Error('the pipe is full'))
  gateway.halt()
  cut.abort()
  assert.match(((await ran) as Said).deny ?? '', /^The script was stopped\.\n.*may have taken effect.*: Bash\.$/)
  child.app.send = send
  gateway.halt()
  assert.deepEqual(await child.until(2), { run: 1, stop: true })
  child.write(line({ run: 1, done: [], stopped: true }))
  await settled()
  gateway.halt()
  assert.equal(child.sent(), 2, 'it has ended')
})

test('a script that was not sent when its conversation ended is not started', async () => {
  let open = () => {}
  const { gateway, child, start } = main({ open: () => new Promise((resolve) => (open = () => resolve(1))) })
  const ran = start('a')
  await settled()
  gateway.end()
  open()
  assert.deepEqual(await ran, { deny: 'Stopped before the script started.' })
  assert.equal(child.sent(), 0)
})

test('scripts that end between turns are announced once, by number alone', async () => {
  const lines: string[] = []
  let isTaken = false
  const { gateway, child, leave } = main({
    submit: async (text) => {
      lines.push(text)
      return isTaken
    },
  })
  const ids = [await leave('a', 1), await leave('b', 3), await leave('c', 5), await leave('d', 7)]
  const end = (run: number) => line({ run, done: [{ text: 'secret' }] })
  child.write(end(1))
  await settled()
  assert.deepEqual(lines, [], 'nothing during a turn')
  gateway.turn(false)
  await settled()
  // The app did not take it, so the next line names all three.
  isTaken = true
  child.write(end(2) + end(3))
  await settled()
  child.write(end(4))
  await settled()
  gateway.turn(true)
  gateway.turn(false)
  await settled()
  gateway.turn(true)
  gateway.turn(false)
  await settled()
  const named = lines.map((text) => ids.filter((id) => text.includes(id)))
  assert.deepEqual(named, [[ids[0]], ids.slice(0, 3), [ids[3]]])
  assert.ok(lines.every((text) => !text.includes('secret')))
})

test('at most 256 scripts run or wait to be taken', async () => {
  const { gateway, child, start, wait } = main()
  const ran = Array.from({ length: 256 }, (_, i) => start(String(i), 60))
  await child.until(256)
  assert.match(((await start('more')) as Said).deny ?? '', /^Busy: 256/)
  child.write(line({ run: 1, done: [] }))
  await ran[0]
  const id = start('more')
  assert.deepEqual((await child.until(257)).source, 'more')
  await child.until(258)
  child.write(line({ run: 258, out: [] }))
  const number = numberOf(await id)
  child.write(line({ run: 258, done: [{ text: 'x' }] }))
  await settled()
  assert.match(((await start('again')) as Said).deny ?? '', /^Busy: 256/, 'its result was not taken yet')
  assert.match((await wait(number)).result ?? '', /^x\n/)
  void start('again')
  assert.equal((await child.until(259)).source, 'again')
  child.write(Array.from({ length: 260 }, (_, i) => line({ run: i + 1, done: [] })).join(''))
})

test('results that were shown make room, and one that was not is replaced by a note', async () => {
  const { gateway, child, leave, wait } = main()
  const large = 'x'.repeat(40 * 1024 * 1024)
  const ids = [await leave('a', 1), await leave('b', 3), await leave('c', 5)]
  child.write(line({ run: 1, done: [{ text: large }] }))
  assert.ok(((await wait(ids[0])).result?.length ?? 0) > large.length)
  child.write(line({ run: 2, done: [{ text: large }] }))
  await settled()
  child.write(line({ run: 3, done: [{ text: large }] }))
  await settled()
  assert.match((await wait(ids[0])).deny ?? '', /no result|any more/)
  assert.match((await wait(ids[2])).result ?? '', /^\[The output was left out/)
  // A hook changed that answer or hid it: the output stays, but `next` does not give it forever.
  const hidden = await wait(ids[1], 1, () => ({ result: 'hidden' }))
  assert.deepEqual(hidden, { result: 'hidden' })
  const last = await leave('d', 7)
  child.write(line({ run: 4, done: [{ text: 'd' }] }))
  await settled()
  assert.match((await wait('next')).result ?? '', /^d\n/)
  const none = new RegExp(`^No script .* read one again: .*${ids[1]}.*${last}`)
  assert.match((await wait('next')).result ?? '', none)
  const cut = await wait(ids[1], 1, ({ result = '' }) => ({ result: result.slice(large.length) }))
  assert.match(cut.result ?? '', /^\n\[Script \S+ has ended/)
  // It makes room for a new result, and says so.
  await leave('e', 9)
  child.write(line({ run: 5, done: [{ text: large }] }))
  await settled()
  assert.match((await wait(ids[1])).result ?? '', /^\[The output was left out/)
  assert.ok(((await wait('next')).result?.length ?? 0) > large.length)
})

test('a script is not started when its text has no room beside those of the others', async () => {
  const { gateway, child, leave, start, wait } = main()
  const text = 'x'.repeat(4_000_000)
  const ids: string[] = []
  for (let i = 0; i < 16; i++) ids.push(await leave(text, 2 * i + 1))
  assert.match((await start(text)).deny ?? '', /^Busy: .* too large together/)
  // Of the outputs one that was shown would go first. Here none was, so the one that comes gives way.
  child.write(line({ run: 1, done: [{ text: text.slice(0, 3_000_000) }] }))
  child.write(line({ run: 2, done: [{ text }] }))
  await settled()
  assert.match((await wait(ids[1])).result ?? '', /^\[The output was left out/)
  assert.match((await wait(ids[0])).result ?? '', /^xxx/)
  const small = start('small', 0)
  await child.until(34)
  child.write(line({ run: 18, out: [] }))
  assert.equal((await small).deny, undefined)
  gateway.halt()
})

test('output before the first answer counts too, and is let go when nobody can get it', async () => {
  const { gateway, child, leave, start, wait } = main()
  const large = 'x'.repeat(24 * 1024 * 1024)
  const ids = [await leave('a', 1), await leave('b', 3)]
  child.write(line({ run: 1, done: [{ text: large }] }) + line({ run: 2, done: [{ text: large }] }))
  await settled()
  // One that is cut keeps nothing and takes nothing from the others.
  const cut = new AbortController()
  const gone = gateway.run(child.app, 'c', cut.signal, 60)
  await child.until(5)
  child.write(line({ run: 3, out: [{ text: 'c' }] }))
  await settled()
  cut.abort()
  await gone
  child.write(line({ run: 3, out: [{ text: large }] }))
  await settled()
  child.write(line({ run: 3, done: [], stopped: true }))
  assert.ok(((await wait(ids[1])).result?.length ?? 0) > large.length)
  // One that ends in time answers whole, and a result that was shown makes room for it.
  const ran = start('d', 60)
  await child.until(7)
  child.write(line({ run: 4, out: [{ text: large }] }))
  await settled()
  child.write(line({ run: 4, done: [{ text: 'd' }] }))
  assert.deepEqual(await ran, { result: large + '\nd' })
  assert.match((await wait(ids[1])).deny ?? '', /any more/)
  assert.ok(((await wait(ids[0])).result?.length ?? 0) > large.length)
})

test('output before the first answer is left out when no other can make room', async () => {
  const { child, start } = main()
  const large = 'x'.repeat(24 * 1024 * 1024)
  const ran = ['a', 'b', 'c'].map((source) => start(source, 60))
  await child.until(3)
  for (const run of [1, 2, 3]) {
    child.write(line({ run, out: [{ text: large }] }))
    await settled()
  }
  for (const run of [1, 2, 3]) child.write(line({ run, done: [{ text: 'end' }] }))
  const [first, second, third] = await Promise.all(ran)
  assert.deepEqual([first, second], [{ result: large + '\nend' }, { result: large + '\nend' }])
  assert.match(third.result ?? '', /^\[The output was left out.*\]\nend$/)
})

test('an answer that was on its way when its output was left out hides no later one', async () => {
  const { gateway, child, signal, leave, wait } = main()
  await leave('b', 1)
  const ran = gateway.run(child.app, 'a', signal, 0.01, 'x')
  await child.until(4)
  child.write(line({ run: 2, out: [{ text: 'one' }] }))
  const said = (await ran) as Said
  const large = 'x'.repeat(40 * 1024 * 1024)
  child.write(line({ run: 1, done: [{ text: large }] }))
  await settled()
  child.write(line({ run: 2, done: [{ text: large }] }))
  await settled()
  gateway.heard('x', said)
  assert.match((await wait(numberOf(said))).result ?? '', /^\[The output was left out/)
})

test('output that a hook took out of an answer comes with the next one', async () => {
  const { child, start, wait } = main()
  const cut = ({ result = '' }: Said) => ({ result: result.replace('one', '***') })
  const long = start('long', 0.01, cut)
  await child.until(2)
  child.write(line({ run: 1, out: [{ text: 'one' }] }))
  const id = numberOf(await long)
  const look = (said: string, hook?: typeof cut) => {
    const answer = wait(id, 0, hook)
    return settled().then(() => (child.write(line({ run: 1, out: [{ text: said }] })), answer))
  }
  assert.match((await look('two', cut)).result ?? '', /^\*\*\*\ntwo\n/)
  assert.match((await look('three')).result ?? '', /^one\ntwo\nthree\n/)
  assert.match((await look('four')).result ?? '', /^four\n/)
})

test('results that a hook hid count as not shown', async () => {
  const { gateway, child, start, wait } = main()
  const ran = Array.from({ length: 256 }, (_, i) => start(String(i)))
  await child.until(512)
  for (let run = 1; run <= 256; run++) child.write(line({ run, out: [] }))
  const ids = (await Promise.all(ran)).map(numberOf)
  for (let run = 1; run <= 256; run++) child.write(line({ run, done: [] }))
  await settled()
  for (const id of ids) await wait(id, 1, () => ({ deny: 'hidden' }))
  assert.match((await start('more')).deny ?? '', /^Busy: 256/)
  await wait(ids[0])
  void start('more')
  assert.equal((await child.until(513)).source, 'more')
  child.write(line({ run: 258, done: [] }) + line({ run: 257, done: [] }))
})

type Hooks = Record<string, Function>

function hooked() {
  const hooks: Hooks = {}
  register(((name: string, ...rest: unknown[]) => {
    const { key } = rest[0] as { key?: string }
    hooks[name + (key ? '.' + key : '')] = rest.at(-1) as Function
    return { catch: (then: Function) => (hooks[name + '.catch'] = then) }
  }) as never)
  return hooks
}

test("the app's checks get the text of the script that an answer is about", async () => {
  const hooks = hooked()
  const child = fake()
  const seen: object[] = []
  const $ = {
    tool: { list: async () => [{ name: 'Bash', description: '' }], register: async () => {} },
    env: { get: async () => 'C:' },
    fs: { read: async () => '1.2.3' },
    process: {
      open: async () => ({ token: 1 }),
      read: ({ token }: { token: unknown }) => child.app.read(token),
      send: ({ token, text }: { token: unknown; text: string }) => child.app.send(token, text),
    },
    clock: {
      sleep: (ms: number, { signal }: { signal: AbortSignal }) =>
        new Promise<void>((resolve, reject) => {
          const { cancel } = child.app.after(ms, resolve)
          signal.addEventListener('abort', () => {
            cancel()
            reject(new Error('cut'))
          })
        }),
    },
    ui: { status: () => {}, invalidate: () => {} },
    agent: { call: child.app.call },
    prompt: { submit: async () => ({}) },
  }
  const next = Object.assign(async (e: unknown) => e, { signal: new AbortController().signal, called: false })
  // As the app does: the tool's body runs beneath its checks, which can refuse.
  let calls = 0
  let isRefused = false
  const ask = (input: object, agentId?: string) => {
    const beneath = async (e: object) => {
      const { tool_use_id: _, ...input } = e as Record<string, unknown>
      seen.push(input)
      return isRefused ? { deny: 'no' } : hooks['tool.run']($, e, next)
    }
    const e = { ...input, tool_use_id: String(++calls), ...(agentId && { agentId }) }
    return hooks['tool.call']($, e, Object.assign(beneath, next)) as Promise<Said>
  }
  await hooks['session.start']($, { isInteractive: true }, next)
  await hooks['turn.start']($, {}, next)
  const ran = ask({ source: 'a', seconds: 0.01 })
  await child.until(2)
  child.write(line({ run: 1, out: [] }))
  const id = numberOf(await ran)
  child.write(line({ run: 1, done: [{ text: 'a' }] }))
  isRefused = true
  assert.deepEqual(await ask({ wait: 'next' }), { deny: 'no' })
  isRefused = false
  // While one call has a result and waits for the app's checks, another that is refused does not give it free.
  let check = () => {}
  const checking = hooks['tool.call'](
    $,
    { wait: 'next', tool_use_id: 'x' },
    Object.assign(async (e: object) => {
      await new Promise<void>((resolve) => (check = resolve))
      return hooks['tool.run']($, e, next)
    }, next),
  ) as Promise<Said>
  await settled()
  isRefused = true
  await ask({ wait: id })
  isRefused = false
  assert.match((await ask({ wait: 'next' })).result ?? '', /^Ended, not shown yet/)
  check()
  assert.match((await checking).result ?? '', /^a\n/, 'a refusal takes no result away')
  seen.splice(1, seen.length, { wait: id, source: 'a' }, { wait: id, source: 'a' })
  assert.match((await ask({ wait: id })).result ?? '', /^a\n/)
  assert.match((await ask({ stop: id })).result ?? '', /^a\n/)
  const full = [{ wait: id, source: 'a' }, { wait: id, source: 'a' }, { wait: id, source: 'a' }, { stop: id, source: 'a' }]
  assert.deepEqual(seen, [{ source: 'a', seconds: 0.01 }, ...full])
  // A result that the checks refuse to `next` does not stand before the others.
  const two = [ask({ source: 'r', seconds: 0 }), ask({ source: 's', seconds: 0 })]
  await child.until(6)
  child.write(line({ run: 2, out: [] }) + line({ run: 3, out: [] }))
  const [r] = (await Promise.all(two)).map(numberOf)
  child.write(line({ run: 2, done: [{ text: 'r' }] }) + line({ run: 3, done: [{ text: 's' }] }))
  await settled()
  isRefused = true
  assert.deepEqual(await ask({ wait: 'next' }), { deny: 'no' })
  isRefused = false
  assert.match((await ask({ wait: 'next' })).result ?? '', new RegExp(`^s\\n.*not shown yet: ${r}\\.`))
  assert.match((await ask({ wait: 'next' })).result ?? '', /^r\n/)
  // The user's stop, ahead of the end of the turn.
  const long = ask({ source: 'long', seconds: 0 })
  await child.until(8)
  child.write(line({ run: 4, out: [] }))
  await long
  await hooks['session.stop']($, {}, next)
  assert.deepEqual(await child.until(9), { run: 4, stop: true })
  await hooks['turn.complete']($, { isAborted: true }, next)
  child.write(line({ run: 4, done: [], stopped: true }))
  assert.match((await ask({ wait: 'next' })).deny ?? '', /^The script was stopped\./)
  // What is new in an answer that a hook hid comes with the next one.
  const hide = async (input: object, answer: object) => {
    const beneath = async (e: object) => (await hooks['tool.run']($, e, next), answer)
    return hooks['tool.call']($, { ...input, tool_use_id: 'y' }, Object.assign(beneath, next))
  }
  const early = hide({ source: 'e', seconds: 0 }, { result: 'hidden' })
  await child.until(11)
  child.write(line({ run: 5, out: [{ text: 'first' }] }))
  await early
  child.write(line({ run: 5, done: [{ text: 'last' }] }))
  await settled()
  await hide({ wait: 'next' }, { result: 'hidden' })
  const hidden = /read one again: .*?(\S+)\.$/.exec((await ask({ wait: 'next' })).result ?? '')?.[1] ?? ''
  assert.match((await ask({ wait: hidden })).result ?? '', /^first\nlast\n/)
  // A hook that rewrites the input leaves the text alone: the script is not started once more.
  const strip = (input: object) => {
    const beneath = ({ source, tool_use_id }: Record<string, unknown>) =>
      hooks['tool.run']($, { source, tool_use_id }, next)
    return hooks['tool.call']($, { ...input, tool_use_id: 'z' }, Object.assign(beneath, next)) as Promise<Said>
  }
  const sent = child.sent()
  for (const input of [{ wait: id }, { stop: id }, { wait: id, source: 'a' }]) {
    assert.match((await strip(input)).deny ?? '', /nothing was started, shown or stopped/)
  }
  assert.equal(child.sent(), sent)
  // The hook ahead of the checks failed: the body alone shows nothing.
  assert.match(((await hooks['tool.run']($, { wait: id }, next)) as Said).deny ?? '', /shown or stopped/)
  assert.match(hooks['tool.call.catch']($, {}, next).deny, /Nothing was shown or stopped/)
  assert.match((await ask({ source: 'b', wait: id })).deny ?? '', /nothing was started/)
  // A subagent has none of these scripts, and its own answer at their end.
  assert.match((await ask({ wait: id }, 'x')).deny ?? '', /answers at its end/)
  const agent = ask({ source: 'c', seconds: 0 }, 'x')
  await child.until(12)
  await settled()
  assert.equal(child.sent(), 12, 'it is not asked for its output so far')
  child.write(line({ run: 6, done: [{ text: 'c' }] }))
  assert.deepEqual(await agent, { result: 'c' })
  const left = ask({ source: 'd', seconds: 0 })
  await child.until(14)
  child.write(line({ run: 7, out: [] }))
  const last = numberOf(await left)
  await hooks['session.end']($, {}, next)
  assert.deepEqual(await child.until(15), { run: 7, stop: true })
  for (const old of [id, last]) assert.match((await ask({ wait: old })).deny ?? '', /no result of script/)
})

test('the tool is registered only while the own Code Mode is off', async () => {
  const hooks = hooked()
  for (const [tools, registered] of [[['Bash'], 1], [['REPL'], 0]] as const) {
    const specs: { name: string; inputSchema: object }[] = []
    const lines: unknown[] = []
    const $ = {
      tool: { list: async () => tools.map((name) => ({ name })), register: async (spec: never) => specs.push(spec) },
      ui: { status: (line: unknown) => lines.push(line), invalidate: () => {} },
    }
    assert.equal(await hooks['session.start']($, 'e', async (e: unknown) => e), 'e')
    assert.equal(specs.length, registered)
    // The line of the module that was loaded before this one does not stay.
    assert.equal(lines.at(-1) === undefined, registered === 1)
  }
})

const TOOL = 'mcp__local-codemode__run_script'
type Offer = { isOffered: boolean; breakPromptCache?: boolean }

// A session with a fake Gateway that ends each script as `ends` says, or not at all.
async function session(ends: (source: string) => object | undefined, isInteractive = true) {
  const hooks = hooked()
  const child = fake()
  const lines: unknown[] = []
  const names = ['Bash', TOOL]
  let asked = 0
  let opened = 0
  let kept: boolean | undefined
  let mode = 'default'
  const $ = {
    tool: {
      list: async () => names.map((name) => ({ name, description: '', mcp: name.startsWith('mcp__') })),
      register: async () => {},
    },
    env: { get: async () => 'C:' },
    fs: { read: async () => '1.2.3' },
    process: {
      open: async () => ({ token: ++opened }),
      read: ({ token }: { token: unknown }) => child.app.read(token),
      send: async ({ text }: { text: string }) => {
        const { run, source, look } = JSON.parse(text) as Sent
        const end = look ? { out: [] } : source === undefined ? undefined : ends(source as string)
        if (end) child.write(line({ run, ...end }))
      },
    },
    clock: {
      sleep: (ms: number, { signal }: { signal: AbortSignal }) =>
        new Promise<void>((resolve, reject) => {
          // The look at the Worker is late at once, and all else keeps its time.
          const { cancel } = child.app.after(ms === 8000 ? 20 : ms, resolve)
          signal.addEventListener('abort', () => (cancel(), reject(new Error('cut'))))
        }),
    },
    ui: { status: (line: unknown) => lines.push(line), invalidate: () => ++asked },
    agent: { call: child.app.call },
    prompt: { submit: async () => ({}) },
    state: {
      get: async ({ key }: { key: string }) => ({ value: key === 'mode' ? mode : kept }),
      set: async (_: object, value: boolean) => (kept = value),
    },
  }
  const next = Object.assign(async (e: unknown) => e, { signal: new AbortController().signal, called: false })
  const offer = (tool: string, more: object = {}, isOffered = true) =>
    hooks['tool.offer']($, { tool, for: 'list', provider: from(tool), ...more }, async () => ({ isOffered })) as Promise<Offer>
  let calls = 0
  // `refusal`: what a hook beneath says in place of the tool's body, at once or later. `isApp`: the app itself says it, as it
  // does for a No in its dialog, which ends the turn too.
  const ask = (input: object, refusal?: string | Promise<string>, more: object = {}, isApp = false) => {
    const beneath = async (e: object) => {
      if (refusal === undefined) return hooks['tool.run']($, e, next)
      const said = await refusal
      return isApp ? { ref: 1, result: 'Error: ' + said, text: said, isError: true } : { deny: said }
    }
    const e = { ...input, ...more, tool_use_id: String(++calls) }
    return hooks['tool.call']($, e, Object.assign(beneath, next, isApp && { signal: AbortSignal.abort() })) as Promise<Said>
  }
  const rules = () => hooks['state.set.rules']($, 'e', next) as Promise<unknown>
  // The app has changed its mode when it says so.
  const turn = (value: string) => {
    const previous = mode
    mode = value
    return hooks['state.set.mode']($, { value, previous }, next) as Promise<unknown>
  }
  const start = () => hooks['session.start']($, { isInteractive }, next) as Promise<unknown>
  await start()
  // What the app kept with the conversation it goes on with.
  const keep = (value: boolean | undefined) => (kept = value)
  // What the model reads beside a prompt.
  const prompt = async (e: object = {}, enter: Function = next) =>
    ((await hooks['prompt.submit']($, { text: 'x', ...e }, enter)) as { context?: string[] }).context
  const swap = (event: string, e: object = {}, skip?: string) => hooks[event]($, e, async () => ({ skip })) as Promise<unknown>
  const more = { prompt, swap, write: child.write, asked: () => asked, opened: () => opened }
  return { names, lines, offer, ask, rules, turn, start, keep, ...more }
}

const runs = () => ({ done: [{ text: 'runs' }] })
const from = (tool: string) => {
  const [, server] = /^mcp__(.+?)__/.exec(tool) ?? []
  return { plugin: tool === TOOL ? 'local-codemode' : server ? 'mcp:' + server : 'engine' }
}
const HIDDEN = { isOffered: false }
const SHOWN = { isOffered: true, breakPromptCache: true }

test('the main conversation is shown the tool in place of those it covers', async () => {
  const { offer, opened, lines } = await session(runs)
  assert.equal(opened(), 0, 'no process before it is needed')
  for (const tool of ['Bash', 'PowerShell', 'Read', 'Write', 'Edit', 'Glob', 'Grep', 'mcp__a__b', 'mcp__a_local-codemode__b']) {
    assert.deepEqual(await offer(tool), HIDDEN, tool)
  }
  const others = ['Workflow', 'Skill', 'AskUserQuestion', 'ExitPlanMode', 'ToolSearch', 'New', TOOL]
  const own = ['mcp__plugin_local-codemode_codemode__run_code', 'mcp__claude-in-chrome__navigate', 'mcp__computer-use__click']
  for (const tool of [...others, ...own]) assert.deepEqual(await offer(tool), { isOffered: true }, tool)
  for (const tool of ['mcp__other__tool', 'Read']) {
    assert.deepEqual(await offer(tool, { provider: { plugin: 'other' } }), { isOffered: true }, 'the tool of another plugin')
  }
  assert.deepEqual(await offer('Read', { agentId: 'x' }), { isOffered: true })
  assert.deepEqual(await offer('Read', { for: 'call' }), { isOffered: true })
  assert.deepEqual(await offer('Workflow', {}, false), HIDDEN, 'what another hook hides stays hidden')
  assert.equal(opened(), 1)
  assert.equal(lines.at(-1), undefined)
})

test('the model is told the names of the hidden tools of MCP servers, each once in a conversation', async () => {
  const { names, prompt, turn, swap } = await session(runs)
  const say = (...tools: string[]) => 'Tools of MCP servers that scripts can call: ' + tools.join(', ')
  names.push('mcp__a__b', 'mcp__a__c', 'mcp__claude-in-chrome__navigate')
  assert.equal(await prompt({}, async () => ({ drop: 'no' })), undefined)
  assert.equal(await prompt({}, async () => ({ text: 'x' })), undefined, 'a hook beneath took it out')
  assert.deepEqual(await prompt({ context: ['mine'] }), ['mine', say('mcp__a__b', 'mcp__a__c')])
  assert.equal(await prompt(), undefined)
  names.push('mcp__late__d')
  await turn('plan')
  assert.equal(await prompt(), undefined, 'the app names what it shows')
  await turn('default')
  assert.deepEqual(await prompt(), [say('mcp__late__d')])
  await swap('session.compact', { agentId: 'x', trigger: 'auto' })
  await swap('session.compact', { trigger: 'precompute' })
  await swap('session.compact', { trigger: 'manual' }, 'no')
  await swap('session.load', {}, 'no')
  assert.equal(await prompt(), undefined)
  for (const event of ['session.compact', 'session.load']) {
    await swap(event, { trigger: 'auto' })
    assert.deepEqual(await prompt(), [say('mcp__a__b', 'mcp__a__c', 'mcp__late__d')], event)
  }
  for (const shown of [await session(runs, false), await session(() => ({ done: [], error: 'no Worker' }))]) {
    shown.names.push('mcp__a__b')
    assert.equal(await shown.prompt(), undefined)
  }
})

test('nothing is hidden where no script runs', async () => {
  for (const ends of [() => ({ done: [], error: 'no Worker' }), () => undefined, () => ({ done: [{ text: 'else' }] })]) {
    const { offer, lines } = await session(ends)
    assert.deepEqual(await offer('Read'), SHOWN)
    assert.match(String(lines.at(-1)), /^Scripts do not run, so Claude uses its tools directly/)
  }
  const print = await session(runs, false)
  assert.deepEqual(await print.offer('Read'), SHOWN)
  const ruled = await session(runs)
  ruled.names.pop()
  assert.deepEqual(await ruled.offer('Read'), SHOWN)
  assert.equal(print.opened() + ruled.opened(), 0)
})

test('the other tools come back when scripts stop running, and not for an error of one', async () => {
  let isDown = false
  const { offer, ask, asked, lines, start, keep } = await session((source) => {
    if (isDown) return { done: [], error: 'no Worker' }
    return source === 'bad' ? { done: [], error: 'Error: x' } : runs()
  })
  assert.deepEqual(await offer('Read'), HIDDEN)
  const before = asked()
  assert.deepEqual(await ask({ source: 'bad' }), { deny: 'Error: x' })
  assert.deepEqual(await offer('Read'), HIDDEN)
  assert.equal(asked(), before)
  isDown = true
  assert.deepEqual(await ask({ source: 'a' }), {
    deny: 'no Worker\nYour other tools come back with one of your next steps. Use them directly then.',
  })
  assert.equal(asked(), before + 1)
  assert.deepEqual(await offer('Read'), SHOWN)
  assert.match(String(lines.at(-1)), /^Scripts do not run, so Claude gets/)
  isDown = false
  assert.deepEqual(await ask({ source: 'a' }), { result: 'runs' })
  assert.deepEqual(await offer('Read'), SHOWN, 'they stay for the session')
  await start()
  assert.deepEqual(await offer('Read'), SHOWN, 'also after the plugin was loaded again')
  keep(undefined)
  await start()
  assert.deepEqual(await offer('Read'), HIDDEN)
  assert.equal(lines.at(-1), undefined)
})

test('a script that goes on alone and ends with an error brings the tools back when no other runs', async () => {
  let isDown = false
  const { offer, ask, write } = await session((source) => (isDown ? { done: [], error: 'no Worker' } : source === 'long' ? { out: [] } : runs()))
  assert.deepEqual(await offer('Read'), HIDDEN)
  await ask({ source: 'long', seconds: 0 })
  write(line({ run: 2, done: [], error: 'Error: x' }))
  await settled()
  assert.deepEqual(await offer('Read'), HIDDEN)
  await ask({ source: 'long', seconds: 0 })
  isDown = true
  // Nobody waits for it, and its image keeps the error from being a refusal.
  write(line({ run: 4, done: [{ image: 'data:image/png;base64,AA==' }], error: 'the Worker ended' }))
  await settled()
  assert.deepEqual(await offer('Read'), SHOWN)
})

test('plan mode shows the other tools, and leaving it hides them at once', async () => {
  const { offer, turn, asked } = await session(runs)
  assert.deepEqual(await offer('Read'), HIDDEN)
  const before = asked()
  await turn('acceptEdits')
  assert.equal(asked(), before)
  await turn('plan')
  assert.equal(asked(), before + 1)
  assert.deepEqual(await offer('Read'), SHOWN)
  assert.deepEqual(await offer(TOOL), { isOffered: true })
  await turn('default')
  assert.equal(asked(), before + 2)
  assert.deepEqual(await offer('Read'), { ...HIDDEN, breakPromptCache: true })
  // The module that is loaded again in plan mode was not asked there yet.
  const again = await session(runs)
  await again.turn('plan')
  await again.turn('default')
  assert.deepEqual(await again.offer('Read'), { ...HIDDEN, breakPromptCache: true })
})

test('nothing of a conversation goes over to the next one in the same process', async () => {
  let isDown = false
  const { offer, ask, turn, swap, start, lines, write } = await session((source) => {
    // Down, the script ends with an error and the look at the Worker gets no answer.
    if (isDown) return source === 'a' ? { done: [], error: 'Error: x' } : undefined
    return source === 'long' ? { out: [] } : runs()
  })
  assert.deepEqual(await offer('Read'), HIDDEN)
  await ask({ source: 'long', seconds: 0 })
  write(line({ run: 2, note: 'half' }))
  await settled()
  assert.match(String(lines.at(-1)), /half/)
  await turn('plan')
  await turn('default')
  isDown = true
  const late = ask({ source: 'a' })
  await settled()
  await swap('session.end')
  await swap('session.load')
  isDown = false
  assert.deepEqual(await offer('Read'), HIDDEN, 'also without a word on the cache')
  await late
  write(line({ run: 2, done: [], stopped: true }))
  await settled()
  assert.equal(lines.at(-1), undefined)
  assert.deepEqual(await offer('Read'), HIDDEN)
  await start()
  assert.deepEqual(await offer('Read'), HIDDEN, 'nothing was kept')
})

test('the other tools come back when this one is refused twice in a row or taken away', async () => {
  const refused = await session(runs)
  await refused.offer('Read')
  assert.deepEqual(await refused.ask({ source: 'a' }, 'no'), { deny: 'no' })
  assert.deepEqual(await refused.ask({ source: 'a' }), { result: 'runs' })
  assert.deepEqual(await refused.ask({ source: 'a' }, 'no'), { deny: 'no' })
  assert.deepEqual(await refused.ask({ source: 'a' }, 'no', { agentId: 'x' }), { deny: 'no' }, 'an agent has its own tools')
  assert.deepEqual(await refused.ask({ wait: 'next' }, 'no'), { deny: 'no' }, 'no new script')
  assert.deepEqual(await refused.ask({ source: 'a' }), { result: 'runs' })
  // One that began meanwhile stands between two refusals, whenever the word of the first comes.
  let say = (_: string) => {}
  const late = refused.ask({ source: 'a' }, new Promise<string>((resolve) => (say = resolve)))
  assert.deepEqual(await refused.ask({ source: 'a' }), { result: 'runs' })
  say('no')
  assert.deepEqual(await late, { deny: 'no' })
  assert.deepEqual(await refused.ask({ source: 'a' }, 'no'), { deny: 'no' })
  assert.deepEqual(await refused.offer('Read'), HIDDEN)
  assert.match((await refused.ask({ source: 'a' }, 'no')).deny ?? '', /^no\nYour other tools come back/)
  assert.deepEqual(await refused.offer('Read'), SHOWN)

  // A No in the app's dialog ends the turn too.
  const told = await session(runs)
  assert.deepEqual(await told.offer('Read'), HIDDEN)
  const no = { ref: 1, result: 'Error: no', text: 'no', isError: true }
  assert.deepEqual(await told.ask({ source: 'a' }, 'no', {}, true), no)
  assert.deepEqual(await told.ask({ source: 'a' }, 'no', {}, true), no)
  assert.deepEqual(await told.offer('Read'), SHOWN)
  // The app drops what is added to that answer.
  const back = 'Your other tools come back with one of your next steps. Use them directly then.'
  assert.equal(await told.prompt({}, async () => ({ drop: 'no' })), undefined)
  assert.deepEqual(await told.prompt({ context: ['mine'] }), ['mine', back])
  assert.equal(await told.prompt(), undefined, 'once')
  const left = await session(runs)
  for (const _ of 'ab') await left.ask({ source: 'a' }, 'no', {}, true)
  await left.start()
  assert.deepEqual(await left.prompt(), [back], 'after a resume, before which it may not have been said')
  assert.equal(await left.prompt(), undefined)
  // The app starts no session for a clear or a resume inside the process.
  left.keep(undefined)
  await left.swap('session.load', {}, 'no')
  assert.deepEqual(await left.offer('Read'), SHOWN)
  await left.swap('session.load')
  assert.deepEqual(await left.offer('Read'), HIDDEN)
  assert.equal(await left.prompt(), undefined)
  assert.equal(left.lines.at(-1), undefined)
  left.keep(true)
  await left.swap('session.load')
  assert.deepEqual(await left.offer('Read'), SHOWN)
  assert.deepEqual(await left.prompt(), [back])

  // Refused here for want of a place.
  const full = await session((source) => (source === 'long' ? { out: [] } : runs()))
  assert.deepEqual(await full.offer('Read'), HIDDEN)
  await Promise.all(Array.from({ length: 256 }, () => full.ask({ source: 'long', seconds: 0 })))
  assert.match((await full.ask({ source: 'a' })).deny ?? '', /^Busy: .* Nothing was started\.$/)
  assert.match((await full.ask({ source: 'a' })).deny ?? '', /^Busy: .*\nYour other tools come back/)
  assert.deepEqual(await full.offer('Read'), SHOWN)

  // Refused by the Gateway.
  const long = await session((source) =>
    source === 'long'
      ? { done: [], error: 'Too long.', begun: false }
      : source === 'bad'
        ? { done: [], error: 'Nothing was started.' }
        : runs(),
  )
  assert.deepEqual(await long.offer('Read'), HIDDEN)
  assert.deepEqual(await long.ask({ source: 'long' }), { deny: 'Too long.' })
  assert.deepEqual(await long.ask({ source: 'a' }), { result: 'runs' })
  assert.deepEqual(await long.ask({ source: 'long' }), { deny: 'Too long.' })
  for (let i = 0; i < 2; i++) assert.deepEqual(await long.ask({ source: 'bad' }), { deny: 'Nothing was started.' }, 'its own words')
  assert.deepEqual(await long.offer('Read'), HIDDEN)
  assert.deepEqual(await long.ask({ source: 'long', seconds: 0 }), { deny: 'Too long.' })
  assert.match((await long.ask({ source: 'long' })).deny ?? '', /^Too long\.\nYour other tools come back/)

  // The one between two refusals may still begin.
  const three = await session(runs)
  assert.deepEqual(await three.offer('Read'), HIDDEN)
  const [x, y] = [three.ask({ source: 'a' }, 'no'), three.ask({ source: 'a' }, new Promise<string>((resolve) => (say = resolve)))]
  const z = three.ask({ source: 'a' }, 'no')
  assert.deepEqual([await x, await z], [{ deny: 'no' }, { deny: 'no' }])
  assert.deepEqual(await three.offer('Read'), HIDDEN)
  say('no')
  assert.match((await y).deny ?? '', /^no\nYour other tools come back/)

  const hidden = await session(runs)
  assert.deepEqual(await hidden.offer('Read'), HIDDEN)
  const before = hidden.asked()
  assert.deepEqual(await hidden.offer(TOOL, {}, false), HIDDEN)
  assert.equal(hidden.asked(), before + 1)
  assert.deepEqual(await hidden.offer('Read'), SHOWN)

  const ruled = await session(runs)
  assert.deepEqual(await ruled.offer('Read'), HIDDEN)
  await ruled.rules()
  assert.deepEqual(await ruled.offer('Read'), HIDDEN)
  ruled.names.pop()
  await ruled.rules()
  assert.deepEqual(await ruled.offer('Read'), SHOWN)
})
