import type { On } from 'claude-code'

// One tool that runs a script in an isolated Worker of local-codemode. The Worker can do nothing by itself: each call
// of a script comes back here and is made with $.agent.call, so the app's rules, hooks and prompts decide it.

const NAME = 'run_script'
const TOOL = 'mcp__local-codemode__run_script'

const DESCRIPTION = `Runs JavaScript in an isolated local Worker, with the tools of this session as functions. Use it when a task needs several tool calls, a loop, parallel calls, or a large result cut down before you read it. Claude Code still checks each call as if you had made it, and may ask the user.

The source is top-level code. await works and there is no return:
- await tools.NAME(input) calls a tool with the input it always takes, for example tools.Read({file_path}). In a name, write every character that JavaScript does not allow as _ (mcp__my-server__x is tools.mcp__my_server__x). Names that are then the same get a number each: see ALL_TOOLS. It resolves to {text, result}: the text you would have read, and the tool's own record. It throws when the call is refused or fails.
- text(value) and image(dataUrl) add to what you get back. Nothing else of the script reaches you.
- ALL_TOOLS lists {name, description}. store(key, value) and load(key) keep JSON for later scripts of this session. setTimeout works.
- There is no import, file, network or process access except through tools.
Limits: 64 KiB of source, 128 calls, six at a time, one hour, 1 MiB of output. A script that failed is not run again: calls that finished stay done, so check before you repeat a change.`

const SPEC = {
  name: NAME,
  description: DESCRIPTION,
  inputSchema: {
    type: 'object',
    properties: {
      source: { type: 'string', description: 'The JavaScript to run.' },
    },
    required: ['source'],
    additionalProperties: false,
  },
  isDeferred: false,
  runsCode: true,
  isConcurrencySafe: true,
} as const

// No script starts a script, and the app refuses Workflow here.
const isOffered = (name: string) =>
  name !== 'REPL' && name !== 'Workflow' && !/^mcp__(plugin_)?local-codemode_/.test(name)

type Item = { text?: string; image?: string; audio?: string }
type Line = {
  run: number
  call?: number
  tool?: string
  input?: unknown
  drop?: number
  note?: string
  done?: Item[]
  error?: string | null
  stopped?: boolean
}
type Answer = { value: unknown } | { error: string }

// What a script needs of the app. The tests give their own.
export type App = {
  open(): Promise<unknown>
  read(token: unknown): Promise<{ stream?: string; text?: string; exit?: unknown }>
  send(token: unknown, text: string): Promise<void>
  tools(): Promise<{ name: string; description: string }[]>
  call(
    tool: string,
    input: Record<string, unknown>,
    signal: AbortSignal,
  ): Promise<{ deny?: string; isError?: true; text?: string; result?: unknown; context?: readonly string[] }>
  note(text: string): void
}

const words = (error: unknown) => (error instanceof Error ? error.message : String(error))

// The longest line the Gateway reads and the app sends at once.
const MAX_LINE = 4 * 1024 * 1024
const fits = (text: string) =>
  text.length * 3 <= MAX_LINE || new TextEncoder().encode(text).length <= MAX_LINE

type Child = {
  token: unknown
  isGone: boolean
  // Reads of several scripts are open at once. Their pieces are put together in the order they were asked for.
  asked: number
  taken: number
  pieces: Map<number, string>
  rest: string
}

// The Gateway process of this session, shared by its scripts and opened by the first one.
export class Gateway {
  #child: Promise<Child> | undefined
  #serial = 0
  #scripts = new Map<number, (line: Line) => void>()

  async #open(app: App): Promise<Child> {
    for (;;) {
      const held = this.#child
      const child = await held?.catch(() => undefined)
      if (child?.isGone === false) return child
      // Nothing waits between this look and the new promise, so of several scripts only one opens a process.
      if (this.#child === held) break
    }
    this.#child = app
      .open()
      .then((token) => ({ token, isGone: false, asked: 0, taken: 0, pieces: new Map(), rest: '' }))
    return this.#child
  }

  // `isOver`: the script that asked was stopped or has ended, so the app may cut its read, which says nothing about the
  // process and takes no piece.
  async #read(app: App, child: Child, isOver: () => boolean) {
    const at = child.asked++
    let piece = ''
    try {
      const got = await app.read(child.token)
      if (got.exit !== undefined) child.isGone = true
      else if (got.stream === 'stdout') piece = got.text ?? ''
    } catch {
      if (!isOver()) child.isGone = true
    }
    child.pieces.set(at, piece)
    while (child.pieces.has(child.taken)) {
      child.rest += child.pieces.get(child.taken)
      child.pieces.delete(child.taken++)
    }
    const lines = child.rest.split('\n')
    child.rest = lines.pop() ?? ''
    try {
      for (const text of lines) {
        const line = JSON.parse(text) as Line
        const hear = this.#scripts.get(line.run)
        if (hear) hear(line)
        // Its stop did not get through, or it would not call any more.
        else if (line.call !== undefined) {
          app.send(child.token, JSON.stringify({ run: line.run, stop: true }) + '\n').catch(() => {})
        }
      }
    } catch {
      child.isGone = true
    }
  }

  async run(app: App, source: string, signal: AbortSignal) {
    const tools = (await app.tools()).filter((tool) => isOffered(tool.name))
    const run = ++this.#serial
    const first = { source, tools: tools.map((tool) => [tool.name, tool.description]) }
    if (!fits(JSON.stringify({ run, ...first }) + '\n')) {
      return { deny: 'The script and the tool list are over 4 MiB. Nothing was started.' }
    }
    const child = signal.aborted ? undefined : await this.#open(app)
    if (child === undefined || signal.aborted) return { deny: 'Stopped before the script started.' }
    const heard: Line[] = []
    let isOver = false
    let wake = () => {}
    this.#scripts.set(run, (line) => {
      heard.push(line)
      wake()
    })
    const open = new Map<number, { tool: string; cut: AbortController }>()
    const context: string[] = []
    // Why the script cannot go on, when an answer did not reach it.
    let lost: string | undefined
    const say = async (line: object) => {
      await app.send(child.token, JSON.stringify({ run, ...line }) + '\n')
    }
    const stop = () => {
      say({ stop: true }).catch(() => {})
      for (const { cut } of open.values()) cut.abort()
      wake()
    }
    signal.addEventListener('abort', stop, { once: true })
    // A call that was open at the end was given to the app and may have taken effect. It is named, and never made again.
    const unknown = () => {
      const names = [...open.values()].map(({ tool }) => tool)
      return names.length === 0
        ? ''
        : `\nThese calls were open and may have taken effect. Check before you repeat them: ${names.join(', ')}.`
    }
    try {
      try {
        await say(first)
      } catch (error) {
        // Other scripts read from the process and see its end. Alone, nobody would, so the next script opens another.
        if (this.#scripts.size === 1) child.isGone = true
        throw error
      }
      let reading: Promise<void> | undefined
      for (;;) {
        // The app cuts whatever a stopped hook still asks for, reads included.
        if (signal.aborted) return { deny: 'The script was stopped.' + unknown() }
        if (lost !== undefined) {
          stop()
          return { deny: lost + unknown() }
        }
        const line = heard.shift()
        if (line === undefined) {
          if (child.isGone) {
            return { deny: 'The local-codemode Gateway ended, and the script with it.' + unknown() }
          }
          // Each script keeps a read of its own open: the app counts a hook's time while it waits for anything else.
          reading ??= this.#read(app, child, () => isOver || signal.aborted).finally(() => {
            reading = undefined
          })
          const more = new Promise<void>((resolve) => {
            wake = resolve
          })
          if (heard.length === 0) await Promise.race([more, reading])
        } else if (line.done !== undefined) {
          if (line.stopped) return { deny: 'The script was stopped.' + unknown() }
          const shown = shape(line.done, line.error, unknown())
          if (context.length === 0) return shown
          // A refusal takes no context beside it.
          if (shown.deny !== undefined) return { deny: [shown.deny, ...context].join('\n') }
          return { ...shown, context }
        } else if (line.drop !== undefined) {
          open.get(line.drop)?.cut.abort()
        } else if (line.note !== undefined) {
          app.note(line.note)
        } else if (line.call !== undefined && line.tool !== undefined) {
          const { call, tool, input } = line
          // The script no longer waits for it, so it is not made at all.
          if (heard.some((later) => later.drop === call || later.done !== undefined)) continue
          const cut = new AbortController()
          open.set(call, { tool, cut })
          void answer(app, tool, input, cut.signal, context).then(async (given) => {
            // A cut call is no answer: whether it took effect is not known.
            if (cut.signal.aborted) return
            open.delete(call)
            const size = 'The call finished, but its result is over 4 MiB, too large for a script. Do not repeat it for '
            const small = { error: size + 'this reason if it changed something. Ask for less.' }
            try {
              const isWhole = fits(JSON.stringify({ run, call, ...given }) + '\n')
              await say({ call, ...(isWhole ? given : small) })
            } catch (error) {
              lost = `The answer of ${tool} did not reach the script (${words(error)}), so it was stopped. The call finished.`
              wake()
            }
          })
        }
      }
    } finally {
      isOver = true
      this.#scripts.delete(run)
      signal.removeEventListener('abort', stop)
      for (const { cut } of open.values()) cut.abort()
    }
  }
}

async function answer(
  app: App,
  tool: string,
  input: unknown,
  signal: AbortSignal,
  context: string[],
): Promise<Answer> {
  const args = input ?? {}
  if (typeof args !== 'object' || Array.isArray(args)) return { error: 'The input of a tool is an object.' }
  try {
    const ran = await app.call(tool, args as Record<string, unknown>, signal)
    if (ran.context !== undefined) context.push(...ran.context)
    if (ran.deny !== undefined) return { error: ran.deny }
    if (ran.isError) return { error: ran.text ?? 'The tool failed.' }
    return { value: { text: ran.text ?? '', result: ran.result } }
  } catch (error) {
    return { error: words(error) }
  }
}

function shape(items: Item[], error: string | null | undefined, unknown: string) {
  const isShown = (item: Item) => /^data:[^;,]+;base64,/.exec(item.image ?? '')
  const said = items.map((item) => item.text ?? (item.audio ? '[A sound, which cannot be shown here.]' : ''))
  const text = said.filter(Boolean).join('\n')
  if (error) return { deny: [text, error + unknown].filter(Boolean).join('\n') }
  const result = (text || (items.some(isShown) ? '' : 'The script ended without output.')) + unknown
  const images = items.filter(isShown).slice(0, 15)
  if (images.length === 0) return { result }
  const content = [
    ...(result === '' ? [] : [{ type: 'text' as const, text: result }]),
    ...images.map(({ image = '' }) => ({
      type: 'image' as const,
      source: {
        type: 'base64' as const,
        media_type: image.slice(5, image.indexOf(';')) as 'image/png',
        data: image.slice(image.indexOf(',') + 1),
      },
    })),
  ]
  return { result: result || 'Images', content }
}

export function register(on: On) {
  const gateway = new Gateway()

  on('session.start', async ($, e, next) => {
    if ((await $.tool.list()).some((tool) => tool.name === 'REPL')) {
      $.ui.status("local-codemode: Claude Code's own Code Mode is on, so its script tool stays off here.")
    } else {
      await $.tool.register(SPEC)
    }
    return next(e)
  })

  // Behind the app's permission check for this tool.
  on('tool.run', { tool: TOOL }, async ($, e, next) => {
    const { source } = e as { source?: unknown }
    if (typeof source !== 'string') return { deny: 'source must be a string.' }
    const { agentId } = e
    const app: App = {
      async open() {
        const bin = (await $.env.get('LOCALAPPDATA')) + '\\local-codemode\\bin\\'
        const version = await $.fs.read(bin + 'current').catch(() => '')
        if (!/^\d+\.\d+\.\d+$/.test(version)) {
          throw new Error('local-codemode is not installed yet. The plugin installs it when a session starts.')
        }
        return (await $.process.open({ argv: [bin + version + '\\codemode-gateway.exe', 'claude'] })).token
      },
      read: (token) => $.process.read({ token: token as never }),
      send: (token, text) => $.process.send({ token: token as never, text }),
      tools: () => $.tool.list(),
      call: (tool, input, signal) => $.agent.call({ tool, input, ...(agentId && { agentId }) }, { signal }),
      note: (text) => $.ui.status(text),
    }
    try {
      return await gateway.run(app, source, next.signal)
    } catch (error) {
      return { deny: 'The script did not run: ' + words(error) }
    }
  })
}
