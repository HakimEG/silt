import { describe, expect, it } from 'vitest'
import type { AgentStatus, BusEvent } from './api'
import { type Live, heard } from './session'
import { NOTHING_SAID, shown, unrecorded } from './unrecorded'

const status = (streaming: string, thinking = ''): AgentStatus =>
  ({ agent: 'fake', state: 'working', streaming, thinking, permissions: [], questions: [] }) as unknown as AgentStatus

const start: Live = {
  changes: 0,
  deltas: null,
  agent: status(''),
  preset: 'ask_before_commands',
  tool: { id: null, text: '' },
  said: NOTHING_SAID,
  began: 0,
}

const text = (kind: 'message' | 'thought', said: string, after: number | null = null): BusEvent => ({
  event: 'agent_text',
  thread: 't',
  kind,
  text: said,
  tool_use_id: null,
  restart: false,
  after,
})

describe('heard', () => {
  it('adds streamed words up between whole statuses, which replace them', () => {
    let live = [text('thought', 'Hm'), text('thought', 'm.'), text('message', 'Hello'), text('message', ' there')].reduce(
      (state, event) => heard(state, event, 4),
      start,
    )
    expect(live.agent?.thinking).toBe('Hmm.')
    expect(live.agent?.streaming).toBe('Hello there')
    expect(live.began).toBe(4)
    live = heard(live, { event: 'agent', thread: 't', status: status('Hello there, all') }, 4)
    expect(live.agent?.streaming).toBe('Hello there, all')
    live = heard(live, text('message', '!'), 4)
    expect(live.agent?.streaming).toBe('Hello there, all!')
  })

  it('keeps what was said once a status drops it as recorded', () => {
    const live = heard(heard(start, text('message', 'Done.'), 2), { event: 'agent', thread: 't', status: status('') }, 2)
    expect(live.said.text).toBe('Done.')
    expect(live.agent?.streaming).toBe('')
  })

  it('ignores words with no agent to say them', () => {
    const none = { ...start, agent: null }
    expect(heard(none, text('message', 'x'), 0)).toBe(none)
  })
  // Silt hands a refusal back as a prompt as soon as the turn ends, so a history fetched before the words are heard
  // can already hold them and that prompt after them.
  it('words already in the history when heard are found from where the daemon says they began', () => {
    const reply = 'I was not allowed to run git push. Asked the person: allowed. Ran it after all.'
    const history = [
      ...Array.from({ length: 7 }, (_, index) => ({
        index,
        kind: index === 0 ? 'user' : 'tool_call',
        text: '',
      })),
      { index: 7, kind: 'tool_result', text: 'ran' },
      { index: 8, kind: 'assistant', text: reply },
      { index: 9, kind: 'user', text: "Silt's Auto check refused `git push`" },
    ]
    let live = heard(start, text('message', reply, 7), history.length)
    expect(live.began).toBe(7)
    expect(shown(live.agent!, live.said, live.began, history).text).toBe('')
    live = heard(live, { event: 'agent', thread: 't', status: status('') }, history.length)
    expect(live.said.text).toBe(reply)
    expect(unrecorded(live.said, history).text).toBe('')
  })

  it('a status names where the words it streams began', () => {
    const live = heard(
      { ...start, agent: null },
      {
        event: 'agent',
        thread: 't',
        status: { ...status('Hi'), said_after: 3 },
      },
      9,
    )
    expect(live.began).toBe(3)
  })
})
