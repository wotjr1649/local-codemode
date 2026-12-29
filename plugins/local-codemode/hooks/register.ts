import type { EngineInterface, On } from 'claude-code'

// One tool that runs a script in an isolated Worker of local-codemode. The Worker can do nothing by itself: each call
// of a script comes back here and is made with $.agent.call, so the app's rules, hooks and prompts decide it.

const NAME = 'run_script'
const TOOL = 'mcp__local-codemode__run_script'

const DESCRIPTION = `Runs JavaScript in an isolated local Worker, with the tools of this session as functions. Reading, searching and editing files, commands and MCP servers that are not among your own tools are reached here, so use it for them, for a single call too, and put the calls that belong together into one script. Beside those tools it is for work that needs several calls, a loop, parallel calls, or a large result cut down before you read it. Claude Code still checks each call as if you had made it, and may ask the user.

The source is top-level code. await works and there is no return:
- await tools.NAME(input) calls a tool with the input it always takes, for example tools.Read({file_path}). In a name, write every character that JavaScript does not allow as _ (mcp__my-server__x is tools.mcp__my_server__x). Names that are then the same get a number each: see ALL_TOOLS. It resolves to {text, result}: the text you would have read, and the tool's own record. It throws when the call is refused or fails.
- The usual ones: tools.Read({file_path, offset?, limit?}), tools.Write({file_path, content}), tools.Edit({file_path, old_string, new_string, replace_all?}), tools.Glob({pattern, path?}), tools.Grep({pattern, path?, glob?, output_mode?: "content" | "files_with_matches" | "count", head_limit?}), tools.Bash({command, timeout?}). Not every session has them all.
- text(value) and image(dataUrl) add to what you get back. Nothing else of the script reaches you.
- ALL_TOOLS lists {name, description} of every tool, those of MCP servers too. Look there before you say that something cannot be done. store(key, value) and load(key) keep JSON for later scripts of this session. setTimeout works.
- There is no import, file, network or process access except through tools.
In the main conversation a script that runs longer than seconds answers with its number, its output so far and "still runs", and goes on alone. {wait: "next"} answers when the next one ends, {wait: number} for that one, also again for a result you have seen, and {stop: number} ends it. Its calls are made only while your turn runs, so take its result before you end the turn. In a subagent and in a -p run every script answers at its end.
Limits: 64 KiB of source, 128 calls, six at a time, one hour, 1 MiB of output. A script that failed is not run again: calls that finished stay done, so check before you repeat a change.`

const SPEC = {
  name: NAME,
  description: DESCRIPTION,
  inputSchema: {
    type: 'object',
    properties: {
      source: { type: 'string', description: 'The JavaScript to run. Leave it out with wait or stop.' },
      wait: { type: 'string', description: 'The number of a script that goes on alone, or "next".' },
      stop: { type: 'string', description: 'The number of the script to end.' },
      seconds: {
        type: 'number',
        description: 'How long to wait for the end: 10 for a new script and 240 for wait if left out, at most 3600.',
      },
    },
    additionalProperties: false,
  },
  isDeferred: false,
  runsCode: true,
  isConcurrencySafe: true,
} as const

// No script starts a script, and the app refuses Workflow here.
const isOffered = (name: string) =>
  name !== 'REPL' && name !== 'Workflow' && !/^mcp__(plugin_)?local-codemode_/.test(name)

// These do the same from a script, those of a connected MCP server also before the model has loaded them. The model must load
// the tools of a browser or the desktop itself. What is not known here, the tool of another plugin for one, stays shown.
const COVERED = new Set(['Bash', 'PowerShell', 'Read', 'Write', 'Edit', 'Glob', 'Grep'])
const isCovered = (name: string, from: string) =>
  from.startsWith('mcp:')
    ? isOffered(name) && !/^mcp__(claude-in-chrome|computer-use)__/.test(name)
    : from === 'engine' && COVERED.has(name)

type Item = { text?: string; image?: string; audio?: string }
type Line = {
  run: number
  call?: number
  tool?: string
  input?: unknown
  drop?: number
  note?: string
  out?: Item[]
  done?: Item[]
  error?: string | null
  stopped?: boolean
  // False with the end of a script that the Gateway did not start.
  begun?: boolean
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
  note(text: string | undefined): void
  after(ms: number, then: () => void): { cancel(): void }
  // One line to the main conversation. False when the app did not take it.
  submit(text: string): Promise<boolean>
  // Has the app ask again which tools the main conversation is shown.
  offer(): void
  // Keeps with the conversation that its tools came back, and tells whether they did.
  keepDirect(): Promise<unknown>
  isDirect(): Promise<boolean>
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
  // Without text: the process has ended.
  pieces: Map<number, string | undefined>
  rest: string
  isFollowed: boolean
}

type Script = {
  id: string
  run: number
  source: string
  child: Child
  app: App
  // The main conversation's: it can go on after its first answer, and its calls wait while no turn runs.
  canLeave: boolean
  items: Item[]
  size: number
  shown: number
  looks: number
  context: string[]
  // Calls that were not given to the app yet, and those that were.
  due: Map<number, Line>
  open: Map<number, { tool: string; cut: AbortController }>
  // Why it was told to stop. Its end comes later, with the output that is left.
  why?: string
  end?: { error: string; unknown: string }
  // What became of the answer with its end behind the hooks of the app: none was given yet, it came through whole, a hook
  // changed it, or it is gone, the number included.
  fate: 'new' | 'told' | 'changed' | 'hidden'
  isTaken: boolean
  isAnnounced: boolean
  // Its first call was cut, so nobody gets what it still puts out.
  isCut: boolean
  isRefused?: boolean
}

// An answer on its way through the app's hooks: its text and how much of the output it holds.
type Given = { script: Script; text: string; to: number; isEnd: boolean; isAll: boolean }

// Scripts that run or have a result that was not shown, and the characters, two bytes each, of all that is kept.
const MAX_SCRIPTS = 256
const MAX_KEPT = 64 * 1024 * 1024
const NOTE = '[The output was left out: the results that wait to be shown are too large together.]'

const weigh = (items: Item[]) =>
  items.reduce((sum, { text = '', image = '', audio = '' }) => sum + text.length + image.length + audio.length, 0)

// The Gateway process of this session, shared by its scripts and opened by the first one.
export class Gateway {
  // The app outside of any hook, where scripts can go on alone.
  main: App | undefined
  // Called when a script of the main conversation ended with an error that no stop asked for.
  failed = () => {}
  // Called when a script was not refused before its start, with the call that asked for it.
  began = (_call: string) => {}
  #child: Promise<Child> | undefined
  #serial = 0
  // Part of each number, so that none is used twice when the app loads the plugin again.
  #load = Math.random().toString(36).slice(2, 10)
  #talk = 0
  #running = new Map<number, Script>()
  // The scripts that went on alone, also after their end.
  #kept = new Map<string, Script>()
  #given = new Map<string, Given>()
  // What each open call of the tool was about when the app's checks got it.
  asked = new Map<string, string>()
  #waiting = new Set<() => void>()
  #isTurn = false
  #isTelling = false
  #note = ''
  #trouble = ''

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
      .then((token) => ({ token, isGone: false, asked: 0, taken: 0, pieces: new Map(), rest: '', isFollowed: false }))
    return this.#child
  }

  #wake() {
    const waiting = [...this.#waiting]
    this.#waiting.clear()
    for (const wake of waiting) wake()
  }

  // `isOver`: the hook that asked has ended or was stopped, so the app may cut its read, which says nothing about the
  // process and takes no piece.
  async #read(app: App, child: Child, isOver: () => boolean) {
    const at = child.asked++
    let piece: string | undefined
    try {
      const got = await app.read(child.token)
      if (got.exit === undefined) piece = got.stream === 'stdout' ? (got.text ?? '') : ''
    } catch {
      if (isOver()) piece = ''
    }
    child.pieces.set(at, piece)
    let isLost = false
    while (child.pieces.has(child.taken)) {
      const next = child.pieces.get(child.taken)
      if (next === undefined) isLost = true
      else child.rest += next
      child.pieces.delete(child.taken++)
    }
    const lines = child.rest.split('\n')
    child.rest = lines.pop() ?? ''
    try {
      for (const text of lines) {
        const line = JSON.parse(text) as Line
        const script = this.#running.get(line.run)
        if (script) this.#hear(script, line)
        // Its stop did not get through, or it would not call any more.
        else if (line.call !== undefined) this.#halt(app, child, line.run)
      }
    } catch {
      isLost = true
    }
    if (isLost) this.#lose(child)
    this.#go()
    this.#tell()
    this.#wake()
  }

  #lose(child: Child) {
    child.isGone = true
    for (const script of [...this.#running.values()]) {
      if (script.child === child) this.#finish(script, 'The local-codemode Gateway ended, and the script with it.')
    }
  }

  #hear(script: Script, line: Line) {
    const items = line.out ?? line.done
    if (items !== undefined) {
      if (!script.isCut) {
        script.items = script.items.concat(items)
        script.size += weigh(items)
      }
      script.isRefused = line.begun === false
      if (line.out !== undefined) script.looks++
      else this.#finish(script, line.stopped ? (script.why ?? 'The script was stopped.') : (line.error ?? ''))
      // One that may still end in time keeps its output, and the others make room.
      if (script.canLeave) this.#makeRoom(0, script)
    } else if (line.drop !== undefined) {
      script.due.delete(line.drop)
      script.open.get(line.drop)?.cut.abort()
    } else if (line.note !== undefined) {
      this.#note = line.note
      this.#status(script.app)
    } else if (line.call !== undefined) {
      script.due.set(line.call, line)
    }
  }

  // Makes the calls that are due. It follows the lines of a read, so one that its script gave up in them is not made.
  #go() {
    for (const script of this.#running.values()) {
      if (script.why !== undefined || (script.canLeave && !this.#isTurn)) continue
      for (const [call, { tool = '', input }] of script.due) {
        script.due.delete(call)
        const cut = new AbortController()
        script.open.set(call, { tool, cut })
        void answer(script.app, tool, input, cut.signal, script.context).then(async (given) => {
          // A cut call is no answer: whether it took effect is not known.
          if (cut.signal.aborted) return
          script.open.delete(call)
          const size = 'The call finished, but its result is over 4 MiB, too large for a script. Do not repeat it for '
          const small = { error: size + 'this reason if it changed something. Ask for less.' }
          try {
            const isWhole = fits(JSON.stringify({ run: script.run, call, ...given }) + '\n')
            await this.#say(script, { call, ...(isWhole ? given : small) })
          } catch (error) {
            const why = 'The answer of ' + tool + ' did not reach the script (' + words(error) + '), so it was stopped.'
            this.#stop(script, why + ' The call finished.')
          }
        })
      }
    }
  }

  async #say(script: Script, line: object) {
    await script.app.send(script.child.token, JSON.stringify({ run: script.run, ...line }) + '\n')
  }

  // No call of the script leaves any more. One of the main conversation has ended when the Gateway says so. Until then it
  // counts as one that runs, and each further stop is sent again. Any other ends at once for the hook that waits for it.
  #stop(script: Script, why = 'The script was stopped.') {
    if (script.end) return
    script.why ??= why
    for (const { cut } of script.open.values()) cut.abort()
    this.#halt(script.app, script.child, script.run)
    if (script.canLeave) this.#status(script.app)
    else this.#finish(script, why)
  }

  // A stop that the app could not send, for one because too much waited to be sent, is sent again, for ten minutes.
  #halt(app: App, child: Child, run: number, tries = 600) {
    app.send(child.token, JSON.stringify({ run, stop: true }) + '\n').catch(() => {
      if (!child.isGone && tries > 1) app.after(1000, () => this.#halt(app, child, run, tries - 1))
    })
  }

  // Nothing of the script goes to the app any more. A call that is still open was given to the app and may have taken
  // effect. It is named, and never made again.
  #finish(script: Script, error: string) {
    script.end = { error, unknown: unknown(script) }
    script.due.clear()
    this.#running.delete(script.run)
    for (const { cut } of script.open.values()) cut.abort()
    // Among those that have ended, the first comes first.
    if (this.#kept.delete(script.id)) this.#kept.set(script.id, script)
    if (script.canLeave) this.#status(script.app)
    this.#wake()
    if (script.canLeave && error !== '' && script.why === undefined) this.failed()
  }

  // Waits until `isMet` or the time is over. A read of its own stays open: the app counts a hook's time while it waits
  // for anything else.
  async #until(app: App, child: Child, signal: AbortSignal, isMet: () => boolean, seconds?: number) {
    let isOver = false
    let isLate = false
    let reading: Promise<void> | undefined
    const wake = () => this.#wake()
    const late = () => {
      isLate = true
      wake()
    }
    // Outside of the hook, whose own time a wait for the clock would be.
    const timer = seconds === undefined ? undefined : (this.main ?? app).after(seconds * 1000, late)
    signal.addEventListener('abort', wake)
    try {
      while (!isMet() && !isLate && !signal.aborted && !child.isGone) {
        reading ??= this.#read(app, child, () => isOver || signal.aborted).finally(() => {
          reading = undefined
        })
        await Promise.race([reading, new Promise<void>((resolve) => this.#waiting.add(resolve))])
      }
    } finally {
      isOver = true
      timer?.cancel()
      signal.removeEventListener('abort', wake)
    }
  }

  // Reads for the scripts whose hooks have ended.
  async #follow(main: App, child: Child) {
    if (child.isFollowed) return
    child.isFollowed = true
    while (!child.isGone && [...this.#running.values()].some((script) => script.canLeave && script.child === child)) {
      await this.#read(main, child, () => false)
    }
    child.isFollowed = false
  }

  #alone = () => [...this.#kept.values()].filter(({ end }) => end === undefined)
  #ended = () => [...this.#kept.values()].filter(({ end, fate }) => end !== undefined && fate === 'new')

  #status(app: App) {
    const isAlone = (script: Script) => script.canLeave && (script.why !== undefined || this.#kept.has(script.id))
    const count = [...this.#running.values()].filter(isAlone).length
    const runs = count === 0 ? '' : count + (count === 1 ? ' script runs' : ' scripts run')
    app.note([this.#trouble, runs, this.#note].filter(Boolean).join('. ') || undefined)
  }

  // Stays in the status line of the main conversation until it is given again.
  warn(trouble: string) {
    this.#trouble = trouble
    if (this.main) this.#status(this.main)
  }

  // Makes room for `more` characters and says whether there is that much. Results that were shown go first, the oldest
  // before the others. One that was not is never dropped: its output is left out, first of those that a hook changed or
  // hid, then of `grown`, or at last when its first answer is still to come. When that is not enough, those that a hook
  // changed go too.
  #makeRoom(more = 0, grown?: Script) {
    let size = more
    for (const script of new Set([...this.#kept.values(), ...this.#running.values()])) {
      if (script.canLeave) size += script.size
    }
    const drop = (fate: Script['fate']) => {
      for (const script of [...this.#kept.values()]) {
        if (size <= MAX_KEPT) return
        if (script.fate !== fate) continue
        this.#kept.delete(script.id)
        size -= script.size
      }
    }
    drop('told')
    const kept = [...this.#kept.values()]
    const past = kept.filter(({ fate }) => fate !== 'new')
    const own = grown ? [grown] : []
    for (const script of [...past, ...(grown && this.#kept.has(grown.id) ? own : []), ...kept, ...own]) {
      if (size <= MAX_KEPT) return true
      const least = script.source.length + NOTE.length
      if (script.size === least) continue
      size += least - script.size
      Object.assign(script, { items: [{ text: NOTE }], size: least, shown: 0 })
      // An answer on its way holds none of what is there now.
      for (const given of this.#given.values()) if (given.script === script) given.to = 0
    }
    drop('changed')
    return size <= MAX_KEPT
  }

  // One line for all that ended while no turn runs. It has numbers only: the app gives it to the model as a message,
  // and what a script put out must not get that weight.
  #tell() {
    const ended = this.#ended().filter(({ isAnnounced }) => !isAnnounced)
    if (this.#isTurn || this.#isTelling || ended.length === 0 || this.main === undefined) return
    const mark = (isAnnounced: boolean) => {
      this.#isTelling = isAnnounced
      for (const script of ended) script.isAnnounced = isAnnounced
    }
    mark(true)
    const names = ended.map(({ id }) => id).join(', ')
    const line = 'run_script: ended without being waited for: ' + names + '. Take each result with wait.'
    this.main.submit(line).then(
      (isIn) => isIn || mark(false),
      () => mark(false),
    )
  }

  // A turn of the main conversation has begun or ended. One that was cut is followed by no line.
  turn(isRunning: boolean, isCut = false) {
    this.#isTurn = isRunning
    if (isRunning) {
      this.#isTelling = false
      this.#go()
    } else if (!isCut) this.#tell()
  }

  // The user's stop ends every script of the main conversation.
  halt() {
    this.#isTurn = false
    for (const script of [...this.#running.values()]) {
      if (!script.canLeave) continue
      script.isAnnounced = true
      this.#stop(script)
    }
  }

  // The conversation is over, and the next one gets none of its scripts.
  end() {
    this.#note = ''
    this.#kept.clear()
    this.#given.clear()
    this.halt()
    this.#talk++
  }

  // `seconds`: how long until a script of the main conversation answers and goes on alone. Others answer at their end.
  // `call`: the app's name for this call of the tool, by which `heard` finds the answer again.
  async run(app: App, source: string, signal: AbortSignal, seconds?: number, call = '') {
    const main = seconds === undefined ? undefined : this.main
    // A call of the main conversation shows that a turn runs, also when it began before the plugin was loaded.
    if (main) this.#isTurn = true
    const talk = this.#talk
    const tools = (await app.tools()).filter((tool) => isOffered(tool.name))
    const run = ++this.#serial
    const first = { source, tools: tools.map((tool) => [tool.name, tool.description]) }
    if (!fits(JSON.stringify({ run, ...first }) + '\n')) {
      return { deny: 'The script and the tool list are over 4 MiB. Nothing was started.' }
    }
    const child = signal.aborted ? undefined : await this.#open(app)
    if (child === undefined || signal.aborted || (main && talk !== this.#talk)) {
      return { deny: 'Stopped before the script started.' }
    }
    const script: Script = {
      id: this.#load + '-' + run,
      run,
      source,
      child,
      app: main ?? app,
      canLeave: main !== undefined,
      items: [],
      size: source.length + NOTE.length,
      shown: 0,
      looks: 0,
      context: [],
      due: new Map(),
      open: new Map(),
      fate: 'new',
      isTaken: false,
      isAnnounced: false,
      isCut: false,
    }
    const hidden = [...this.#kept.values()].filter(({ fate }) => fate === 'hidden')
    if (new Set([...this.#running.values(), ...this.#ended(), ...hidden]).size >= MAX_SCRIPTS) {
      const why = 'Busy: ' + MAX_SCRIPTS + ' scripts run or have a result that you did not take. Nothing was started.'
      return { deny: why }
    }
    if (main && !this.#makeRoom(script.size)) {
      return { deny: 'Busy: the scripts that run or wait to be taken are too large together. Nothing was started.' }
    }
    this.#running.set(run, script)
    const stop = () => this.#stop(script)
    signal.addEventListener('abort', stop, { once: true })
    try {
      try {
        await this.#say(script, first)
      } catch (error) {
        // Other scripts read from the process and see its end. Alone, nobody would, so the next script opens another.
        if (this.#running.size === 1) child.isGone = true
        this.#running.delete(run)
        throw error
      }
      const isOver = () => script.end !== undefined
      await this.#until(app, child, signal, () => isOver() || script.why !== undefined, main && seconds)
      if (main && !isOver()) {
        if (script.why === undefined) await this.#look(app, script, signal)
        else await this.#until(app, child, signal, isOver, 5)
      }
      if (!script.isRefused) this.began(call)
      if (main && !script.end) {
        void this.#follow(main, child)
        if (signal.aborted || talk !== this.#talk) {
          Object.assign(script, { isCut: true, items: [], size: script.source.length + NOTE.length })
          return { deny: 'The script was stopped.' + unknown(script) }
        }
        this.#kept.set(script.id, script)
        this.#makeRoom(0, script)
        this.#status(main)
      }
      return this.#answer(script, call)
    } finally {
      signal.removeEventListener('abort', stop)
    }
  }

  // Whether a fixed script that calls nothing runs to its end. Undefined when it finds no place, which says neither.
  async works(app: App) {
    const cut = new AbortController()
    let timer: { cancel(): void } | undefined
    const late = new Promise<{ deny: string }>((resolve) => {
      timer = (this.main ?? app).after(8000, () => {
        cut.abort()
        resolve({ deny: '' })
      })
    })
    try {
      const said = await Promise.race([this.run(app, 'text("runs")', cut.signal), late])
      if (said.deny?.startsWith('Busy')) return undefined
      return said.deny === undefined && said.result === 'runs'
    } catch {
      return false
    } finally {
      timer?.cancel()
    }
  }

  // Asks for the output so far. The Gateway answers within a second, also for a script that is busy.
  async #look(app: App, script: Script, signal: AbortSignal) {
    const { looks } = script
    const isAsked = await this.#say(script, { look: true }).then(
      () => true,
      () => false,
    )
    if (!isAsked) return
    await this.#until(app, script.child, signal, () => script.end !== undefined || script.looks > looks, 5)
  }

  // Finds the script that an answer will be about, before the app's checks, so that they see its text with the call.
  // For "next" that is one that has ended and that no other call takes, once there is one.
  async pick(app: App, wait: string, seconds: number, signal: AbortSignal) {
    const named = this.#kept.get(wait)
    if (wait !== 'next' && named === undefined) return undefined
    let found = named
    const isMet = () => {
      if (named) return named.end !== undefined
      found ??= this.#ended().find(({ isTaken }) => !isTaken)
      if (found) found.isTaken = true
      return found !== undefined || this.#alone().length === 0
    }
    const child = (named ?? this.#alone()[0])?.child
    if (!isMet() && child) await this.#until(app, child, signal, isMet, seconds)
    return found
  }

  find = (id: string) => this.#kept.get(id)

  // The app's checks refused the answer that `next` was to give. The others come before it now.
  putBack(script: Script) {
    if (this.#kept.delete(script.id)) this.#kept.set(script.id, script)
  }

  // Answers `wait` and `stop`, behind the app's checks. Only with the script's own text did they see what the answer
  // is about.
  async take(app: App, asked: { wait?: string; stop?: string; source?: string }, signal: AbortSignal, call = '') {
    const { wait, stop, source } = asked
    if (wait !== undefined && stop !== undefined) return { deny: 'Give wait or stop, not both.' }
    const id = wait ?? stop ?? ''
    if (signal.aborted) return { deny: 'Stopped before the answer.' }
    if (id === 'next') {
      const again = [...this.#kept.keys()].slice(-20).join(', ')
      const none = 'No script goes on alone, and every result was shown.'
      return { result: this.#others() || none + (again && ' To read one again: ' + again + '.') }
    }
    const script = this.#kept.get(id)
    if (script === undefined) {
      if (id.startsWith(this.#load + '-')) return { deny: 'There is no result of script ' + id + ' here any more.' }
      const lost = 'Script ' + id + ' is not known here. If the plugin was loaded again or the session was resumed, '
      const effect = 'it was lost with that, and what its last calls did is not known. Check before you repeat them.'
      return { deny: lost + effect }
    }
    if (source !== script.source) {
      const text = 'The text of script ' + id + ' did not come with its number, so nothing was started, shown or '
      return { deny: text + 'stopped. Give source for a new script, or wait or stop alone.' }
    }
    if (stop !== undefined) {
      this.#stop(script)
      await this.#until(app, script.child, signal, () => script.end !== undefined, 5)
    } else if (!script.end && script.why === undefined) await this.#look(app, script, signal)
    if (signal.aborted) return { deny: 'Stopped before the answer.' }
    return this.#answer(script, call)
  }

  #others(but?: Script) {
    const names = (scripts: Script[]) => scripts.filter((script) => script !== but).map(({ id }) => id)
    const [ended, alone] = [names(this.#ended()), names(this.#alone())]
    return [
      ended.length === 0 ? '' : 'Ended, not shown yet: ' + ended.join(', ') + '.',
      alone.length === 0 ? '' : 'Still running: ' + alone.join(', ') + '.',
    ]
      .filter(Boolean)
      .join(' ')
  }

  // Only here an answer counts as shown: it came back through the hooks beneath with all its text. Otherwise its output
  // comes again with the next answer, and it is kept.
  heard(call: string, answer: { deny?: string; text?: string; result?: unknown }) {
    const given = this.#given.get(call)
    this.#given.delete(call)
    if (given === undefined) return false
    const { script, text, to, isEnd, isAll } = given
    const back = answer.deny ?? answer.text ?? (typeof answer.result === 'string' ? answer.result : '')
    const isWhole = back.includes(text.trim())
    if (isWhole) script.shown = to
    if (!isEnd || script.fate === 'told' || (isWhole && !isAll)) return true
    script.fate = isWhole ? 'told' : back.includes(script.id) ? 'changed' : 'hidden'
    return true
  }

  // The output that was not shown yet. A result that was shown whole is shown whole again.
  #answer(script: Script, call: string) {
    const { end, id, items } = script
    const from = script.fate === 'told' && script.shown === items.length ? 0 : script.shown
    const isKept = this.#kept.has(id)
    // The app takes 15 images in one answer and, beside one, 50,000 characters. An error of up to 8,000, 8 calls and 256
    // numbers in the last lines take less than 20,000 of them. The rest comes next.
    let [to, images, size] = [from, 0, 0]
    for (const item of items.slice(from)) {
      images += Number(isImage(item))
      size += said(item).length + 1
      if (isKept && to > from && images > 0 && (images > 15 || size > 30_000)) break
      to++
    }
    const isAll = to === items.length
    const stopping = ' was told to stop and has not ended yet. Take its end with wait.'
    const goes = script.why === undefined ? ' still runs. Take its result with wait.' : stopping
    const over = isAll ? ' has ended.' : ' has ended, and there is more of its output. Take it with wait and this number.'
    const state = 'Script ' + id + (end ? over : goes)
    const tail = isKept ? '\n[' + [state, this.#others(script)].filter(Boolean).join(' ') + ']' : ''
    const none = end ? 'The script ended without ' + (from > 0 ? 'more ' : '') + 'output.' : 'No output yet.'
    const calls = end?.unknown ?? (script.why === undefined ? '' : unknown(script))
    const shown = shape(items.slice(from, to), end?.error, calls + tail, none, isKept)
    const text = shown.deny ?? shown.result
    if (isKept) this.#given.set(call, { script, text, to, isEnd: end !== undefined, isAll })
    const context = script.context.splice(0)
    if (context.length === 0) return shown
    // A refusal takes no context beside it.
    if (shown.deny !== undefined) return { deny: [shown.deny, ...context].join('\n') }
    return { ...shown, context }
  }
}

// The calls that are open when a script is stopped or lost.
function unknown({ open }: Script) {
  if (open.size === 0) return ''
  const names = [...open.values()].map(({ tool }) => tool).join(', ')
  return '\nThese calls were open and may have taken effect. Check before you repeat them: ' + names + '.'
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

const said = ({ text, audio }: Item) => text ?? (audio ? '[A sound, which cannot be shown here.]' : '')
const isImage = (item: Item) => /^data:[^;,]+;base64,/.test(item.image ?? '')

// `tail` follows the output or the error, and `none` stands for output that there is none of. A refusal holds no image, so
// `isKept`, for a script whose output was promised, puts the error beside the images instead.
function shape(items: Item[], error: string | undefined, tail: string, none: string, isKept: boolean) {
  const text = items.map(said).filter(Boolean).join('\n')
  const failed = [text, error + tail].filter(Boolean).join('\n')
  if (error && !(isKept && items.some(isImage))) return { deny: failed }
  const result = error ? failed : (text || (items.some(isImage) ? '' : none)) + tail
  const images = items.filter(isImage).slice(0, 15)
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

type Asked = { source?: string; wait?: string; stop?: string; seconds?: number }

const about = ({ wait, stop }: Asked) => JSON.stringify([wait, stop])

const span = (seconds: unknown, usual: number) =>
  typeof seconds === 'number' && seconds >= 0 ? Math.min(seconds, 3600) : usual

const DIRECT = { plugin: 'local-codemode', key: 'isDirect' } as const

// The part of the app that scripts use, as a hook or the session holds it. It stands at the top of the file because the
// app does not load a module that gives its `$` to a function declared elsewhere (`claude plugin validate` says so).
const part = ($: EngineInterface, agentId?: string): App => ({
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
  after(ms, then) {
    const stop = new AbortController()
    // Also when the app refuses the wait: then the time is over at once.
    $.clock.sleep(ms, { signal: stop.signal }).then(then, then)
    return { cancel: () => stop.abort() }
  },
  submit: async (text) => (await $.prompt.submit({ text, wait: false })).drop === undefined,
  offer: () => $.ui.invalidate('tool.offer'),
  keepDirect: () => $.state.set(DIRECT, true, { lasts: 'transcript' }),
  isDirect: async () => (await $.state.get(DIRECT)).value === true,
})

const isInPlan = async ($: EngineInterface) => (await $.state.get({ plugin: 'engine', key: 'mode' })).value === 'plan'

const BACK = 'Your other tools come back with one of your next steps. Use them directly then.'

export function register(on: On) {
  const gateway = new Gateway()
  // Whether the main conversation is shown this tool in place of those it covers. A look at the Worker settles it before the
  // first answer. After a no it stays so until the next start, and in a conversation that got its tools back for good.
  let covers: Promise<boolean> | undefined
  // The new scripts are counted in the order they were asked for: the calls whose script did not begin yet, and the numbers of
  // those that were refused before it did.
  const fresh = new Map<string, number>()
  let last = 0
  let refused: number[] = []
  let checking: Promise<void> | undefined
  // The tools were shown for plan mode and may still be in the list.
  let hasPlanned = false
  // The hidden tools whose names the model was told.
  const named = new Set<string>()
  // The model was not told yet that its other tools come back.
  let isOwed = false

  const look = async (main: App) => {
    if (await main.isDirect()) {
      // Maybe the conversation ended before the model was told.
      isOwed = true
      return false
    }
    // A rule of the user can take this tool away.
    if (!(await main.tools()).some(({ name }) => name === TOOL)) return false
    const isRunning = (await gateway.works(main)) === true
    if (!isRunning) gateway.warn('Scripts do not run, so Claude uses its tools directly.')
    return isRunning
  }
  const isCovering = () => (covers ??= gateway.main ? look(gateway.main).catch(() => false) : Promise.resolve(false))

  // What was already said of the calls stays true: nothing is called again here.
  const uncover = (why: string) => {
    covers = Promise.resolve(false)
    gateway.warn(why + ', so Claude gets its other tools back.')
    // Not kept, a resume may hide them once more.
    gateway.main?.keepDirect().catch(() => gateway.warn(why + '. This could not be kept for a resume.'))
    gateway.main?.offer()
  }

  // An error can mean that no script runs any more. Several at a time ask once.
  const check = () =>
    (checking ??= (async () => {
      const { main } = gateway
      if (!main || !(await isCovering())) return
      const its = covers
      // Not when another conversation began meanwhile.
      if ((await gateway.works(main)) === false && covers === its) uncover('Scripts do not run')
    })().finally(() => (checking = undefined)))
  gateway.failed = () => void check()
  gateway.began = (call) => fresh.delete(call)

  // For a module that was loaded again and for another conversation, which starts no session. The app does not ask again for
  // the list by itself.
  const begin = () => {
    covers = undefined
    checking = undefined
    refused = []
    hasPlanned = false
    named.clear()
    isOwed = false
    gateway.warn('')
    gateway.main?.offer()
  }

  on('session.start', async ($, e, next) => {
    if ((await $.tool.list()).some((tool) => tool.name === 'REPL')) {
      $.ui.status("Claude Code's own Code Mode is on, so its script tool stays off here.")
    } else {
      gateway.main = e.isInteractive ? part($) : undefined
      // The line of the module that ran before this one was loaded stays otherwise.
      $.ui.status(undefined)
      await $.tool.register(SPEC)
      begin()
    }
    return next(e)
  })

  // Only what the model of the main conversation is shown. The tools stay in the session, where scripts and agents call them
  // and the app checks each call.
  on('tool.offer', async ($, e, next) => {
    const offer = await next(e)
    if (e.for !== 'list' || e.agentId !== undefined) return offer
    if (e.tool === TOOL) {
      if (!offer.isOffered && (await isCovering())) uncover('The script tool is not shown')
      return offer
    }
    if (!offer.isOffered || !isCovered(e.tool, e.provider.plugin)) return offer
    // At once when they come back. Hidden from an older conversation, they wait for its next compaction, but not after plan
    // mode: the app asks before each script there, also one that only reads, so there they are shown.
    if (!(await isCovering()) || (await isInPlan($))) return { ...offer, breakPromptCache: true }
    return { isOffered: false, ...(hasPlanned && { breakPromptCache: true }) }
  })

  // The app names the tools of MCP servers to the model, but not those that are hidden. Without their names a model does not
  // look for them, so they are said here with the next prompt, and again when the conversation no longer holds them.
  on('prompt.submit', async ($, e, next) => {
    const isHiding = (await isCovering()) && !(await isInPlan($))
    const names = (isHiding ? await $.tool.list() : [])
      .filter(({ name, mcp, registeredBy }) => mcp && !registeredBy && isCovered(name, 'mcp:') && !named.has(name))
      .map(({ name }) => name)
    if (!isOwed && names.length === 0) return next(e)
    const said = isOwed ? BACK : 'Tools of MCP servers that scripts can call: ' + names.join(', ')
    const entered = await next({ ...e, context: [...(e.context ?? []), said] })
    // Not where the prompt was dropped or a hook beneath took it out.
    if (entered.context?.includes(said)) {
      isOwed = false
      for (const name of names) named.add(name)
    }
    return entered
  })

  on('session.compact', async ($, e, next) => {
    const compacted = await next(e)
    // One made ahead of time changes nothing yet.
    if (e.agentId === undefined && e.trigger !== 'precompute' && compacted.skip === undefined) named.clear()
    return compacted
  })

  on('session.load', async ($, e, next) => {
    const loaded = await next(e)
    if (loaded.skip === undefined) begin()
    return loaded
  })

  on('state.set', { plugin: 'engine', key: 'mode' }, ($, e, next) => {
    // The mode has changed already.
    hasPlanned ||= e.previous === 'plan'
    if ((e.previous === 'plan') !== (e.value === 'plan')) gateway.main?.offer()
    return next(e)
  })

  on('state.set', { plugin: 'engine', key: 'rules' }, async ($, e, next) => {
    const set = await next(e)
    if (covers && (await covers) && !(await $.tool.list()).some(({ name }) => name === TOOL)) uncover('A rule took the script tool away')
    return set
  })

  on('session.end', ($, e, next) => {
    gateway.end()
    return next(e)
  })

  // Ahead of the end of the turn, so that no call leaves in between.
  on('session.stop', ($, e, next) => {
    gateway.halt()
    return next(e)
  })

  on('turn.start', ($, e, next) => {
    if (e.agentId === undefined) gateway.turn(true)
    return next(e)
  })

  on('turn.complete', ($, e, next) => {
    if (e.agentId === undefined) gateway.turn(false, e.isAborted)
    return next(e)
  })

  // Ahead of the app's checks: they get the text of the script that `wait` or `stop` is about. Without that text the
  // body below shows and stops nothing. What comes back is what the checks left of the answer.
  on('tool.call', { tool: TOOL }, async ($, e, next) => {
    const { source, wait, stop, seconds } = e as Asked
    if (e.agentId !== undefined) return next(e)
    let script: Script | undefined
    if (source === undefined && wait !== undefined) {
      script = await gateway.pick(part($), wait, span(seconds, 240), next.signal)
    } else if (source === undefined && stop !== undefined) script = gateway.find(stop)
    const its = script && { ...(wait === undefined ? { stop: script.id } : { wait: script.id }), source: script.source }
    const input = { ...e, ...its }
    gateway.asked.set(e.tool_use_id, about(input as Asked))
    if ((wait ?? stop) === undefined) fresh.set(e.tool_use_id, ++last)
    try {
      const answer = await next(input)
      const isGiven = gateway.heard(e.tool_use_id, answer)
      if (script && wait === 'next' && !isGiven) gateway.putBack(script)
      const at = fresh.get(e.tool_use_id)
      // The app's own No comes as a result with an error.
      if (at === undefined || (answer.deny === undefined && !answer.isError)) return answer
      refused.push(at)
      if ((refused.includes(at - 1) || refused.includes(at + 1)) && (await isCovering())) {
        uncover('Two scripts in a row were refused')
        if (answer.deny !== undefined) return { ...answer, deny: answer.deny + '\n' + BACK }
        // That No ends the turn, and the app drops what is added to it.
        isOwed = true
      }
      return answer
    } finally {
      gateway.asked.delete(e.tool_use_id)
      fresh.delete(e.tool_use_id)
      if (script && wait === 'next') script.isTaken = false
    }
  }).catch(($, e, next) => (next.called ? next(e) : { deny: 'The script tool failed. Nothing was shown or stopped.' }))

  // Behind the app's permission check for this tool.
  on('tool.run', { tool: TOOL }, async ($, e, next) => {
    const { source, wait, stop, seconds } = e as Asked
    const app = part($, e.agentId)
    const canLeave = gateway.main !== undefined && e.agentId === undefined
    // The model reads with an error whether its other tools come back.
    const settled = async <T extends { deny?: string }>(answer: T): Promise<T> => {
      if (answer.deny === undefined || !canLeave || next.signal.aborted || !(await isCovering())) return answer
      await check()
      return (await isCovering()) ? answer : { ...answer, deny: answer.deny + '\n' + BACK }
    }
    // A hook that rewrites the input may leave the text without its number, and that would start the script once more.
    const asked = gateway.asked.get(e.tool_use_id)
    if (asked !== undefined && asked !== about(e as Asked)) {
      return { deny: 'A hook changed what this call is about, so nothing was started, shown or stopped.' }
    }
    try {
      if ((wait ?? stop) === undefined) {
        if (typeof source !== 'string') return { deny: 'Give source, wait or stop.' }
        const until = canLeave ? span(seconds, 10) : undefined
        return await settled(await gateway.run(app, source, next.signal, until, e.tool_use_id))
      }
      if (canLeave) return await settled(await gateway.take(app, { source, wait, stop }, next.signal, e.tool_use_id))
      return { deny: 'Here every script answers at its end, so there is none to wait for or to stop.' }
    } catch (error) {
      return await settled({ deny: 'The script tool failed: ' + words(error) })
    }
  })
}
