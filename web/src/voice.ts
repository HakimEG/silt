// Dictation in the composer (ADR 0061): the microphone's audio goes to the
// daemon's speech helper, or to ElevenLabs Scribe where the workspace's
// choice and rules say so (ADR 0168), and the words stay in a preview until
// the take ends.

import { useQuery } from '@tanstack/react-query'
import { type KeyboardEvent as ReactKeyboardEvent, useCallback, useEffect, useRef, useState } from 'react'
import {
  ApiError,
  type DictationEngine,
  type DictationPlan,
  type VoiceDownload,
  type VoiceEvent,
  type VoiceWhere,
  api,
} from './api'
import { keys } from './query'
import { type Line, localLine, scribeLine } from './voiceLine'

const SPEECH_RATE = 16_000
/** A tenth of a second, so words show as they're said. */
const FRAME_SAMPLES = SPEECH_RATE / 10
const LONGEST_TAKE_MS = 5 * 60 * 1000
const FINISH_WAIT_MS = 10_000
const DOWNLOAD_POLL_MS = 500
/** How many of the latest frames' levels the recording bar draws. */
const LEVELS_KEPT = 160
/** With not one sample above silence this long, the microphone is likely muted. */
const QUIET_AFTER_MS = 1500
/** Held at least this long, the dictation key talks while held; shorter, it's a tap that toggles. */
export const HOLD_MS = 350
const HINT_KEY = 'silt-voice-hint-sessions'
const HINT_SESSIONS = 3

/** Brings audio down to the speech rate, averaging what each output sample covers. */
export class Downsampler {
  private readonly ratio: number
  private position = 0
  private sum = 0
  private count = 0

  constructor(from: number, to = SPEECH_RATE) {
    if (from < to) throw new Error(`can't raise audio from ${from} Hz to ${to} Hz`)
    this.ratio = from / to
  }

  push(input: Float32Array): Float32Array {
    const output: number[] = []
    for (const sample of input) {
      this.sum += sample
      this.count += 1
      this.position += 1
      if (this.position >= this.ratio) {
        this.position -= this.ratio
        output.push(this.sum / this.count)
        this.sum = 0
        this.count = 0
      }
    }
    return Float32Array.from(output)
  }
}

/** Cuts samples of any length into frames of `size`. */
export class Framer {
  private held: number[] = []
  private readonly size: number

  constructor(size: number) {
    this.size = size
  }

  push(samples: Float32Array): Float32Array[] {
    this.held.push(...samples)
    const frames: Float32Array[] = []
    while (this.held.length >= this.size) frames.push(Float32Array.from(this.held.splice(0, this.size)))
    return frames
  }

  /** What's left over, if anything. */
  rest(): Float32Array | undefined {
    if (this.held.length === 0) return undefined
    const rest = Float32Array.from(this.held)
    this.held = []
    return rest
  }
}

/** `value` with `words` in place of what's between `start` and `end`, set off by spaces where they'd run together. */
export function insertWords(value: string, start: number, end: number, words: string): { value: string; caret: number } {
  const before = value.slice(0, start)
  const after = value.slice(end)
  const lead = before !== '' && !/\s$/.test(before) ? ' ' : ''
  const trail = after !== '' && !/^[\s.,;:!?)]/.test(after) ? ' ' : ''
  const inserted = `${lead}${words}${trail}`
  return { value: `${before}${inserted}${after}`, caret: before.length + inserted.length }
}

/** How loud a frame is, from 0 to 1, on a scale that makes speech fill most of it. */
export function level(frame: Float32Array): number {
  if (frame.length === 0) return 0
  let sum = 0
  for (const sample of frame) sum += sample * sample
  const rms = Math.sqrt(sum / frame.length)
  return Math.min(1, Math.sqrt(rms * 8))
}

/** Whether a press of the dictation key that lasted from `down` to `up` held it, or tapped it. */
export function pressed(down: number, up: number): 'hold' | 'tap' {
  return up - down >= HOLD_MS ? 'hold' : 'tap'
}

/** The dictation key, as the composer names it. */
export const DICTATION_KEYS = ['Ctrl', 'M']

/** The dictation key: Ctrl+M, Control even on a Mac, where ⌘M minimises the window. */
export function isDictationKey(event: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'metaKey' | 'altKey' | 'shiftKey'>): boolean {
  return event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === 'm'
}

let hintCounted = false
/** Whether the composer still says how to send and talk: in the first few sessions only, counted once a page load. */
export function showKeyHint(): boolean {
  try {
    const seen = Number(localStorage.getItem(HINT_KEY) ?? '0')
    if (!hintCounted) {
      hintCounted = true
      localStorage.setItem(HINT_KEY, String(seen + 1))
      return seen + 1 <= HINT_SESSIONS
    }
    return seen <= HINT_SESSIONS
  } catch {
    return false
  }
}

/** Why the microphone wouldn't open, said to the person. */
export function microphoneProblem(failure: unknown): string {
  const name = failure instanceof DOMException || failure instanceof Error ? failure.name : ''
  if (name === 'NotAllowedError') return 'Microphone access was refused.'
  if (name === 'NotFoundError') return 'No microphone was found.'
  if (name === 'InvalidStateError')
    return "The audio system wouldn't start. On Linux, install GStreamer's good plugins (gst-plugins-good)."
  return 'The microphone could not be opened.'
}

const WORKLET = `class Silt extends AudioWorkletProcessor {
  process(inputs) {
    const channels = inputs[0]
    if (channels.length > 0) {
      const mono = new Float32Array(channels[0].length)
      for (const channel of channels) channel.forEach((sample, index) => { mono[index] += sample / channels.length })
      this.port.postMessage(mono, [mono.buffer])
    }
    return true
  }
}
registerProcessor('silt-microphone', Silt)`

/** Opens the microphone, passing `onSamples` speech-rate audio; the result closes it. */
async function openMicrophone(onSamples: (samples: Float32Array) => void): Promise<() => void> {
  const stream = await navigator.mediaDevices.getUserMedia({ audio: true })
  const stop = () => stream.getTracks().forEach((track) => track.stop())
  let context: AudioContext | undefined
  try {
    context = new AudioContext()
    await context.resume()
    const url = URL.createObjectURL(new Blob([WORKLET], { type: 'text/javascript' }))
    await context.audioWorklet.addModule(url)
    URL.revokeObjectURL(url)
    const node = new AudioWorkletNode(context, 'silt-microphone')
    const downsampler = new Downsampler(context.sampleRate)
    node.port.onmessage = (message: MessageEvent<Float32Array>) => onSamples(downsampler.push(message.data))
    context.createMediaStreamSource(stream).connect(node)
  } catch (failure) {
    stop()
    void context?.close()
    throw failure
  }
  const opened = context
  return () => {
    stop()
    void opened.close()
  }
}

export type DictationPhase = 'idle' | 'offering' | 'downloading' | 'starting' | 'recording' | 'finishing'

interface Take {
  line: Line | undefined
  closeMicrophone: (() => void) | undefined
  framer: Framer
  phrases: string[]
  /** The loudest sample so far: exactly none means a muted microphone. */
  peak: number
  send: boolean
  /** Let go of before it was recording: it ends as soon as it is. */
  endWhenOpen: boolean
  timers: ReturnType<typeof setTimeout>[]
}

/** Something that stopped a take or came of it; `note` is no fault, such as a take with no words. */
export interface DictationProblem {
  text: string
  tone: 'note' | 'danger'
  /** The settings that would fix it. */
  settings?: 'dictation' | 'workspaces'
}

/** What a first press offers: the speech model's download, or adding Scribe's key. */
export type DictationOffer = 'model' | 'key'

/** Why a take can't start with `plan`, when it can't. */
export function planProblem(plan: DictationPlan): DictationProblem | undefined {
  const refused = plan.engine === 'local' ? plan.refused_local : plan.refused_elevenlabs
  if (refused) return { text: `${capital(refused)}.`, tone: 'danger', settings: 'workspaces' }
  if (plan.engine === 'elevenlabs' && plan.offline)
    return { text: 'Offline: dictation through ElevenLabs is off.', tone: 'note', settings: 'dictation' }
  return undefined
}

/** Why Scribe's token couldn't be had, said to the person. */
export function tokenProblem(failure: unknown): DictationProblem {
  const unreachable: DictationProblem = { text: "Couldn't reach ElevenLabs. Check the connection and try again.", tone: 'danger' }
  if (!(failure instanceof ApiError)) return unreachable
  if (failure.status === 422) return { text: 'ElevenLabs refused the key.', tone: 'danger', settings: 'dictation' }
  if (failure.status === 502) return unreachable
  return { text: `${capital(failure.message.replace(/^(offline|no key): /, ''))}.`, tone: 'danger' }
}

function capital(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1)
}

/** Where a take's voice goes, for the microphone's title. */
export function dictationTitle(engine: DictationEngine | undefined, refused?: string | null): string {
  if (refused) return `${capital(refused)}.`
  const where = engine === 'elevenlabs' ? 'your voice goes to ElevenLabs' : 'your voice stays on this machine'
  return `Dictate, or hold ${DICTATION_KEYS.join('+')} to talk; ${where}`
}

export function microphoneAvailable(): boolean {
  return typeof navigator !== 'undefined' && navigator.mediaDevices?.getUserMedia !== undefined
}

/**
 * One composer's dictation. `onText` gets the words once a take ends, and
 * whether to send them. Only one take runs per composer, and it ends with it.
 */
export function useDictation({
  enabled,
  at,
  composer,
  onBegin,
  onText,
}: {
  enabled: boolean
  /** Where a take here would be, whose workspace's choice and rules apply. */
  at: VoiceWhere
  composer: string
  /** As a take is asked for, before anything of it shows. */
  onBegin?: () => void
  onText: (text: string, send: boolean) => void
}) {
  const thread = at.thread
  const workspace = at.workspace
  const status = useQuery({
    queryKey: keys.voiceAt(thread, workspace),
    queryFn: () => api.voiceStatus({ thread, workspace }),
    enabled,
    staleTime: 30_000,
  })
  const plan = status.data?.plan
  const available = enabled && microphoneAvailable() && (status.data?.helper === true || plan?.engine === 'elevenlabs')
  const [phase, setPhase] = useState<DictationPhase>('idle')
  const [offer, setOffer] = useState<DictationOffer>('model')
  const [engine, setEngine] = useState<DictationEngine>()
  const [phrases, setPhrases] = useState<string[]>([])
  const [partial, setPartial] = useState('')
  const [problem, setProblem] = useState<DictationProblem>()
  const [download, setDownload] = useState<VoiceDownload>()
  const [levels, setLevels] = useState<number[]>([])
  const [quiet, setQuiet] = useState(false)
  const [since, setSince] = useState<number>()
  /** Talking while the key is held, rather than until it's pressed again. */
  const [holding, setHolding] = useState(false)
  const take = useRef<Take | null>(null)
  const latestOnText = useRef(onText)
  const latestOnBegin = useRef(onBegin)
  useEffect(() => {
    latestOnText.current = onText
    latestOnBegin.current = onBegin
  }, [onText, onBegin])

  const clear = useCallback(() => {
    setPhrases([])
    setPartial('')
    setLevels([])
    setQuiet(false)
    setSince(undefined)
    setHolding(false)
    setPhase('idle')
  }, [])

  /** Lets go of everything the take holds. */
  const release = useCallback((current: Take) => {
    current.timers.forEach(clearTimeout)
    current.closeMicrophone?.()
    current.closeMicrophone = undefined
    current.line?.close()
    if (take.current === current) take.current = null
  }, [])

  const discard = useCallback(() => {
    if (take.current) release(take.current)
    clear()
  }, [clear, release])

  const fail = useCallback(
    (current: Take, message: string) => {
      if (take.current !== current) return
      release(current)
      clear()
      setProblem({ text: message, tone: 'danger' })
    },
    [clear, release],
  )

  const finish = useCallback(
    (current: Take, send: boolean) => {
      if (take.current !== current || !current.closeMicrophone) return
      current.send = send
      current.closeMicrophone()
      current.closeMicrophone = undefined
      current.line?.finish(current.framer.rest())
      setPhase('finishing')
      current.timers.push(setTimeout(() => fail(current, 'Dictation took too long to finish.'), FINISH_WAIT_MS))
    },
    [fail],
  )

  const onEvent = useCallback(
    (current: Take, event: VoiceEvent) => {
      if (take.current !== current) return
      if (event.kind === 'partial') setPartial(event.text)
      else if (event.kind === 'segment') {
        current.phrases.push(event.text)
        setPhrases([...current.phrases])
        setPartial('')
      } else if (event.kind === 'failed') fail(current, event.message)
      else if (event.kind === 'done') {
        const text = current.phrases.join(' ')
        const { peak, send } = current
        release(current)
        clear()
        if (text) latestOnText.current(text, send)
        else
          setProblem({
            text:
              peak === 0
                ? 'Silt heard only silence; your microphone may be muted.'
                : "Silt didn't catch any words. Nothing was added.",
            tone: 'note',
          })
      }
    },
    [clear, fail, release],
  )

  /** Runs a take through the line `open` makes, which may first need a token. */
  const begin = useCallback(
    async (open: () => Promise<Line>) => {
      const opening = open()
      // A failure before the line is wanted is caught where it is.
      opening.catch(() => undefined)
      const current: Take = {
        line: undefined,
        closeMicrophone: undefined,
        framer: new Framer(FRAME_SAMPLES),
        phrases: [],
        peak: 0,
        send: false,
        endWhenOpen: false,
        timers: [],
      }
      take.current = current
      setPhase('starting')
      let closeMicrophone: () => void
      try {
        closeMicrophone = await openMicrophone((samples) => {
          for (const sample of samples) current.peak = Math.max(current.peak, Math.abs(sample))
          for (const frame of current.framer.push(samples)) {
            if (take.current === current) setLevels((shown) => [...shown.slice(1 - LEVELS_KEPT), level(frame)])
            if (current.line?.ready()) current.line.send(frame)
          }
        })
      } catch (failure) {
        fail(current, microphoneProblem(failure))
        return
      }
      if (take.current !== current) {
        closeMicrophone()
        return
      }
      current.closeMicrophone = closeMicrophone
      let line: Line
      try {
        line = await opening
      } catch (failure) {
        if (take.current !== current) return
        release(current)
        clear()
        setProblem(tokenProblem(failure))
        return
      }
      if (take.current !== current) {
        line.close()
        return
      }
      current.line = line
      line.onevent = (event) => onEvent(current, event)
      line.onclose = (why) => fail(current, why ?? 'Dictation stopped unexpectedly.')
      const opened = () => {
        if (take.current !== current) return
        setPhase('recording')
        setSince(Date.now())
        current.timers.push(setTimeout(() => take.current === current && current.peak === 0 && setQuiet(true), QUIET_AFTER_MS))
        if (current.endWhenOpen) finish(current, current.send)
      }
      // It may have opened while the microphone did.
      if (line.ready()) opened()
      else line.onopen = opened
      current.timers.push(setTimeout(() => finish(current, false), LONGEST_TAKE_MS))
    },
    [clear, fail, finish, onEvent, release],
  )

  /**
   * Starts a take with the engine that applies here, or says why it can't: refused by the workspace's rules,
   * offline, or with the model or Scribe's key still to get.
   */
  const start = useCallback(async () => {
    setProblem(undefined)
    if (phase === 'offering') {
      setPhase('idle')
      return
    }
    if (phase !== 'idle') return
    latestOnBegin.current?.()
    let now
    try {
      now = await api.voiceStatus({ thread, workspace })
    } catch {
      setProblem({ text: 'Silt could not reach the speech helper.', tone: 'danger' })
      return
    }
    const where = { thread, workspace }
    const why = planProblem(now.plan)
    setEngine(now.plan.engine)
    if (why) setProblem(why)
    else if (now.plan.engine === 'elevenlabs') {
      if (now.plan.key) await begin(() => api.voiceToken(where).then((take) => scribeLine(take.url)))
      else {
        setOffer('key')
        setPhase('offering')
      }
    } else if (now.model) await begin(() => Promise.resolve(localLine(where)))
    else {
      setOffer('model')
      setPhase('offering')
    }
  }, [begin, phase, thread, workspace])

  /** Ends the take, the words going into the draft, and sent with it when `send`. */
  const end = useCallback(
    (send: boolean) => {
      const current = take.current
      if (!current) return
      if (current.closeMicrophone && current.line?.ready()) finish(current, send)
      else {
        current.endWhenOpen = true
        current.send = send
      }
    },
    [finish],
  )

  /** The mic button: starts a take, or ends one keeping its words. */
  const press = useCallback(async () => {
    if (phase === 'recording' || phase === 'starting') end(false)
    else await start()
  }, [end, phase, start])

  // The dictation key, Ctrl+M: held, it talks until it's let go; tapped, it starts a take that a second tap ends.
  const keyDown = useRef<number | null>(null)
  const onKey = useCallback(
    (event: KeyboardEvent | ReactKeyboardEvent) => {
      if (!available || !isDictationKey(event)) return false
      event.preventDefault()
      if (event.repeat) return true
      if (take.current) {
        end(false)
        return true
      }
      const down = Date.now()
      keyDown.current = down
      // Past the hold, the take lasts only while the key does.
      setTimeout(() => keyDown.current === down && setHolding(true), HOLD_MS)
      void start()
      return true
    },
    [available, end, start],
  )
  useEffect(() => {
    const up = (event: KeyboardEvent) => {
      if (keyDown.current === null || (event.key.toLowerCase() !== 'm' && event.key !== 'Control')) return
      const down = keyDown.current
      keyDown.current = null
      if (pressed(down, Date.now()) === 'hold') end(false)
    }
    window.addEventListener('keyup', up)
    return () => window.removeEventListener('keyup', up)
  }, [end])

  const startDownload = useCallback(async () => {
    setPhase('downloading')
    setDownload(undefined)
    await api.voiceModel({ thread, workspace }).catch(() => undefined)
  }, [thread, workspace])

  useEffect(() => {
    if (phase !== 'downloading') return undefined
    const poll = setInterval(() => {
      api
        .voiceStatus({ thread, workspace })
        .then((now) => {
          setDownload(now.download ?? undefined)
          if (now.model) setPhase('idle')
          else if (now.failed) {
            setProblem({ text: `The speech model couldn't be downloaded: ${now.failed}`, tone: 'danger' })
            setPhase('idle')
          }
        })
        .catch(() => undefined)
    }, DOWNLOAD_POLL_MS)
    return () => clearInterval(poll)
  }, [phase, thread, workspace])

  // A take belongs to the composer it began in.
  useEffect(() => discard, [composer, discard])

  // Escape throws the take away and ⏎ sends it, and nothing else that listens for either should act.
  useEffect(() => {
    if (phase !== 'starting' && phase !== 'recording') return undefined
    const key = (event: KeyboardEvent) => {
      if (event.key === 'Escape') discard()
      else if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && !(event.target instanceof HTMLButtonElement))
        end(true)
      else return
      event.preventDefault()
      event.stopPropagation()
    }
    window.addEventListener('keydown', key, true)
    return () => window.removeEventListener('keydown', key, true)
  }, [phase, discard, end])

  return {
    available,
    /** The engine a take here uses, as last asked; where the voice goes. */
    engine: engine ?? plan?.engine,
    /** Why this workspace's rules refuse its engine, for the microphone's title. */
    refused: plan ? (plan.engine === 'local' ? plan.refused_local : plan.refused_elevenlabs) : null,
    /** The workspace whose key Scribe would use, where it keeps its own. */
    ownKey: plan?.own_key ? plan.workspace_name : null,
    offer,
    phase,
    phrases,
    partial,
    problem,
    download,
    levels,
    quiet,
    since,
    holding,
    press,
    keep: () => end(false),
    send: () => end(true),
    discard,
    onKey,
    startDownload,
    dismissOffer: clear,
  }
}

/** Whether the row under the box has something to say of dictation: the download, or what came of a take. */
export function hasVoiceNote(dictation: Dictation): boolean {
  return dictation.phase === 'downloading' || dictation.problem !== undefined
}

/** Whether a take is under way, from asking for the microphone until its words are in. */
export function taking(phase: DictationPhase): boolean {
  return phase === 'starting' || phase === 'recording' || phase === 'finishing'
}

export type Dictation = ReturnType<typeof useDictation>

/** A take a page started through `dictation` (ADR 0079): stopping it waits for the last words. */
export type PageTake = { stop: () => Promise<void> }

/** Where a page's take would go, for its consent prompt: the engine its thread's workspace uses (ADR 0168). */
export async function pageEngine(thread: string): Promise<DictationEngine> {
  return (await api.voiceStatus({ thread })).plan.engine
}

/**
 * A take for a page in `thread`: the microphone to the engine its workspace uses, its live guesses and settled phrases
 * told to `heard`, until stopped, too long, or failed. Rejects where it can't start: refused, offline, without the
 * speech model or Scribe's key, or with a microphone that won't open.
 */
export async function pageTake(
  thread: string,
  heard: { partial: (text: string) => void; final: (text: string) => void; ended: (reason: string) => void },
): Promise<PageTake> {
  const status = await api.voiceStatus({ thread })
  const why = planProblem(status.plan)
  if (why) throw new Error(why.text)
  let opening: Promise<Line>
  if (status.plan.engine === 'elevenlabs') {
    if (!status.plan.key) throw new Error("Dictation goes through ElevenLabs here, and its key isn't added yet.")
    opening = api.voiceToken({ thread }).then(
      (take) => scribeLine(take.url),
      (failure: unknown) => Promise.reject(new Error(tokenProblem(failure).text)),
    )
  } else {
    if (!status.model) throw new Error("Silt's speech model isn't downloaded yet; dictate once in the composer to get it.")
    opening = Promise.resolve(localLine({ thread }))
  }
  opening.catch(() => undefined)
  const framer = new Framer(FRAME_SAMPLES)
  let line: Line | null = null
  let over = false
  let finished: () => void = () => undefined
  const done = new Promise<void>((resolve) => (finished = resolve))
  const end = (reason: string) => {
    if (over) return
    over = true
    closeMicrophone()
    line?.close()
    finished()
    heard.ended(reason)
  }
  const closeMicrophone = await openMicrophone((samples) => {
    for (const frame of framer.push(samples)) if (line?.ready()) line.send(frame)
  })
  try {
    line = await opening
  } catch (failure) {
    closeMicrophone()
    throw failure
  }
  line.onevent = (event: VoiceEvent) => {
    if (event.kind === 'partial') heard.partial(event.text)
    else if (event.kind === 'segment') heard.final(event.text)
    else if (event.kind === 'failed') end('failed')
    else if (event.kind === 'done') end('stopped')
  }
  line.onclose = () => end('failed')
  const longest = setTimeout(() => void stop(), LONGEST_TAKE_MS)
  const stop = async () => {
    clearTimeout(longest)
    if (over) return
    closeMicrophone()
    if (line?.ready()) {
      line.finish(framer.rest())
      setTimeout(() => end('stopped'), FINISH_WAIT_MS)
      await done
    } else end('stopped')
  }
  document.addEventListener('visibilitychange', () => document.hidden && void stop(), { once: true })
  return { stop }
}
