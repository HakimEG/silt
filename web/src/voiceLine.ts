// The two ways a take is heard (ADR 0168): this machine's speech helper, through the daemon's socket (ADR 0061), or
// ElevenLabs Scribe, straight from the browser with a token that works once. Both speak the same events, so a take
// runs alike whichever hears it.

import { type VoiceEvent, type VoiceWhere, dictationSocket } from './api'

/** The audio's way out and the words' way back, for one take. */
export interface Line {
  /** Whether audio can be sent yet. */
  ready(): boolean
  send(frame: Float32Array): void
  /** That was all the audio, after `rest`: the last words follow, then `done`. */
  finish(rest?: Float32Array): void
  close(): void
  onopen: () => void
  onevent: (event: VoiceEvent) => void
  /** It ended before `done`, saying why where it knows. */
  onclose: (why?: string) => void
}

function blankLine(): Pick<Line, 'onopen' | 'onevent' | 'onclose'> {
  return { onopen: () => undefined, onevent: () => undefined, onclose: () => undefined }
}

/** The daemon's socket to `silt-voice`. */
export function localLine(at: VoiceWhere): Line {
  const socket = dictationSocket(at)
  const line: Line = {
    ...blankLine(),
    ready: () => socket.readyState === WebSocket.OPEN,
    send: (frame) => socket.send(frame.buffer as ArrayBuffer),
    finish: (rest) => {
      if (socket.readyState !== WebSocket.OPEN) return
      if (rest) socket.send(rest.buffer as ArrayBuffer)
      socket.send('finish')
    },
    close: () => socket.close(),
  }
  socket.onopen = () => line.onopen()
  socket.onmessage = (message: MessageEvent<string>) => line.onevent(JSON.parse(message.data) as VoiceEvent)
  socket.onclose = () => line.onclose()
  return line
}

/** Scribe's audio rate: the speech rate Silt already sends at. */
export const SCRIBE_RATE = 16_000

/** Samples as Scribe takes them: 16-bit little-endian PCM, in base64. */
export function pcm16(frame: Float32Array): string {
  const bytes = new Uint8Array(frame.length * 2)
  const view = new DataView(bytes.buffer)
  frame.forEach((sample, index) => {
    const clamped = Math.max(-1, Math.min(1, sample))
    view.setInt16(index * 2, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true)
  })
  let binary = ''
  for (let start = 0; start < bytes.length; start += 0x8000)
    binary += String.fromCharCode(...bytes.subarray(start, start + 0x8000))
  return btoa(binary)
}

/** One message of audio for Scribe; `commit` asks for the words of all sent so far. */
export function audioChunk(frame: Float32Array | null, commit = false): string {
  return JSON.stringify({
    message_type: 'input_audio_chunk',
    audio_base_64: frame ? pcm16(frame) : '',
    commit,
    sample_rate: SCRIBE_RATE,
  })
}

const BUSY = 'ElevenLabs is busy; try again in a moment.'
const PROBLEMS: Record<string, string> = {
  auth_error: 'ElevenLabs refused the key. Check it in Settings › Dictation.',
  quota_exceeded: 'Your ElevenLabs quota is used up.',
  rate_limited: BUSY,
  queue_overflow: BUSY,
  resource_exhausted: BUSY,
  commit_throttled: BUSY,
  session_time_limit_exceeded: 'The take reached the longest ElevenLabs allows.',
  unaccepted_terms: "Accept ElevenLabs' terms in your ElevenLabs account first.",
  insufficient_audio_activity: 'ElevenLabs heard too little sound and stopped listening.',
}

/** What one of Scribe's messages means for a take: the words, or why it stopped. */
export function readScribe(data: string): { events: VoiceEvent[]; committed: boolean } {
  let message: { message_type?: unknown; text?: unknown; error?: unknown }
  try {
    message = JSON.parse(data) as typeof message
  } catch {
    return { events: [], committed: false }
  }
  const kind = typeof message.message_type === 'string' ? message.message_type : ''
  const text = typeof message.text === 'string' ? message.text.trim() : ''
  if (kind === 'partial_transcript') return { events: [{ kind: 'partial', text }], committed: false }
  if (kind === 'committed_transcript') return { events: text ? [{ kind: 'segment', text }] : [], committed: true }
  if (kind in PROBLEMS || kind.endsWith('error') || kind === 'invalid_request' || kind === 'chunk_size_exceeded') {
    const said = typeof message.error === 'string' && message.error ? message.error : kind.replaceAll('_', ' ')
    return {
      events: [{ kind: 'failed', message: PROBLEMS[kind] ?? `ElevenLabs couldn't take the audio: ${said}.` }],
      committed: false,
    }
  }
  return { events: [], committed: false }
}

/** After the last commit's words, how long more may still come before the take is done. */
const SETTLE_MS = 400
/** With no words at all after finishing, how long until the take is done with what it has. */
const QUIET_MS = 3000

/** A take straight to Scribe, at `url` as the daemon gave it. */
export function scribeLine(url: string): Line {
  const socket = new WebSocket(url)
  let opened = false
  let finishing = false
  let over = false
  let settle: ReturnType<typeof setTimeout> | undefined
  const done = (after: number) => {
    clearTimeout(settle)
    settle = setTimeout(() => {
      if (over) return
      over = true
      line.onevent({ kind: 'done' })
    }, after)
  }
  const line: Line = {
    ...blankLine(),
    ready: () => socket.readyState === WebSocket.OPEN,
    send: (frame) => socket.send(audioChunk(frame)),
    finish: (rest) => {
      if (socket.readyState !== WebSocket.OPEN || finishing) return
      finishing = true
      if (rest) socket.send(audioChunk(rest))
      socket.send(audioChunk(null, true))
      done(QUIET_MS)
    },
    close: () => {
      over = true
      clearTimeout(settle)
      socket.close()
    },
  }
  socket.onopen = () => {
    opened = true
    line.onopen()
  }
  socket.onmessage = (message: MessageEvent<string>) => {
    if (over) return
    const { events, committed } = readScribe(message.data)
    for (const event of events) {
      if (event.kind === 'failed') over = true
      line.onevent(event)
    }
    if (finishing && committed && !over) done(SETTLE_MS)
  }
  socket.onclose = () => {
    clearTimeout(settle)
    if (over) return
    over = true
    line.onclose(opened ? 'ElevenLabs ended the take.' : "Couldn't reach ElevenLabs. Check the connection and try again.")
  }
  return line
}
