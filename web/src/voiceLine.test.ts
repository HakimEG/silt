import { describe, expect, it } from 'vitest'
import type { DictationPlan } from './api'
import { ApiError } from './api'
import { dictationTitle, planProblem, tokenProblem } from './voice'
import { audioChunk, pcm16, readScribe } from './voiceLine'
import { rulesLine } from './rules'

const bytes = (base64: string) => [...atob(base64)].map((char) => char.charCodeAt(0))

describe('what Scribe is sent', () => {
  it('turns samples into 16-bit little-endian PCM, clamped', () => {
    expect(bytes(pcm16(Float32Array.from([0, 1, -1, 2])))).toEqual([0, 0, 0xff, 0x7f, 0x00, 0x80, 0xff, 0x7f])
  })

  it('wraps audio in an input_audio_chunk at 16 kHz, and commits with an empty one', () => {
    expect(JSON.parse(audioChunk(Float32Array.from([0])))).toEqual({
      message_type: 'input_audio_chunk',
      audio_base_64: 'AAA=',
      commit: false,
      sample_rate: 16_000,
    })
    expect(JSON.parse(audioChunk(null, true))).toMatchObject({ audio_base_64: '', commit: true })
  })
})

describe('what Scribe says', () => {
  it('is read as a take’s events', () => {
    expect(readScribe('{"message_type":"partial_transcript","text":"hello th"}')).toEqual({
      events: [{ kind: 'partial', text: 'hello th' }],
      committed: false,
    })
    expect(readScribe('{"message_type":"committed_transcript","text":" Hello there. "}')).toEqual({
      events: [{ kind: 'segment', text: 'Hello there.' }],
      committed: true,
    })
    expect(readScribe('{"message_type":"committed_transcript","text":""}')).toEqual({ events: [], committed: true })
    expect(readScribe('{"message_type":"session_started","session_id":"s"}').events).toEqual([])
    expect(readScribe('not json').events).toEqual([])
  })

  it('says why it stopped in Silt’s words', () => {
    expect(readScribe('{"message_type":"auth_error","error":"invalid"}').events).toEqual([
      { kind: 'failed', message: 'ElevenLabs refused the key. Check it in Settings › Dictation.' },
    ])
    expect(readScribe('{"message_type":"quota_exceeded","error":"x"}').events[0]).toEqual({
      kind: 'failed',
      message: 'Your ElevenLabs quota is used up.',
    })
    expect(readScribe('{"message_type":"transcriber_error","error":"boom"}').events[0]).toEqual({
      kind: 'failed',
      message: "ElevenLabs couldn't take the audio: boom.",
    })
  })
})

const plan = (over: Partial<DictationPlan>): DictationPlan => ({
  workspace: 'work',
  workspace_name: 'Work',
  engine: 'elevenlabs',
  refused_local: null,
  refused_elevenlabs: null,
  offline: false,
  own_key: false,
  key: true,
  ...over,
})

describe('whether a take can start', () => {
  it('names the rule that refuses its engine, and points at the workspace', () => {
    const refused = plan({
      refused_elevenlabs:
        "Work's rules refuse ElevenLabs Scribe: acme's policy on silt.acme.dev allows dictation on this machine only",
    })
    expect(planProblem(refused)).toEqual({
      text: "Work's rules refuse ElevenLabs Scribe: acme's policy on silt.acme.dev allows dictation on this machine only.",
      tone: 'danger',
      settings: 'workspaces',
    })
    expect(planProblem({ ...refused, engine: 'local' })).toBeUndefined()
  })

  it('stops Scribe while offline, and only Scribe', () => {
    expect(planProblem(plan({ offline: true }))?.text).toBe('Offline: dictation through ElevenLabs is off.')
    expect(planProblem(plan({ offline: true, engine: 'local' }))).toBeUndefined()
  })

  it('tells a refused key from no connection', () => {
    const answered = (status: number, said: string) => Object.assign(new ApiError(said), { status })
    expect(tokenProblem(answered(422, 'ElevenLabs refused the key')).settings).toBe('dictation')
    expect(tokenProblem(answered(502, "couldn't reach")).text).toMatch(/Couldn't reach ElevenLabs/)
    expect(tokenProblem(answered(409, 'no key: add your ElevenLabs key in Settings › Dictation')).text).toBe(
      'Add your ElevenLabs key in Settings › Dictation.',
    )
  })

  it('says where the voice goes on the microphone', () => {
    expect(dictationTitle('elevenlabs')).toBe('Dictate, or hold Ctrl+M to talk; your voice goes to ElevenLabs')
    expect(dictationTitle('local')).toBe('Dictate, or hold Ctrl+M to talk; your voice stays on this machine')
  })
})

it('names the dictation rule among the rules in effect', () => {
  expect(rulesLine({ dictation: ['local'] })).toBe('dictation on the machine only')
  expect(rulesLine({ max_preset: 'plan', dictation: ['local', 'elevenlabs'] })).toBe('at most Plan · dictation anywhere')
})
