import { expect, test } from 'vitest'
import type { HistoryEntry } from './api'
import { clock, computerSteps, keyInput, latestRun, profileOf } from './computer'

const entry = (index: number, kind: string, text: string, more: Partial<HistoryEntry> = {}): HistoryEntry =>
  ({
    index,
    thread: 't',
    origin: 'own',
    kind,
    text,
    time_ms: index * 1000,
    rewound: false,
    tool: null,
    outcome: null,
    side: null,
    task: null,
    ...more,
  }) as HistoryEntry

const call = (index: number, name: string, input: object, id = `c${index}`): HistoryEntry =>
  entry(index, 'tool_call', `${name} ${JSON.stringify(input)}`, {
    tool: { id, name, kind: 'other', subject: null, detail: null, subagent: null, questions: [] },
  })

const failed = (index: number, call: string): HistoryEntry =>
  entry(index, 'tool_result', 'Not executed', { outcome: { call, failed: true, exit_code: null, answers: [] } })

test('the computer steps are the computer server’s calls, with what each acted on', () => {
  const steps = computerSteps([
    call(1, 'Bash', { command: 'cargo build' }),
    call(2, 'mcp__computer__screenshot', {}),
    call(3, 'mcp__computer__left_click', { coordinate: [120, 132] }),
    call(4, 'mcp__computer__type', { text: 'q3.csv' }),
    call(5, 'mcp__computer__zoom', { region: [340, 216, 940, 584] }),
    call(6, 'mcp__computer__key', { text: 'ctrl+s' }),
    call(7, 'computer.computer', { actions: [{ type: 'click' }, { type: 'screenshot' }] }),
    failed(8, 'c7'),
  ])
  expect(steps.map((step) => [step.action, step.on, step.failed])).toEqual([
    ['screenshot', '', false],
    ['left_click', '(120, 132)', false],
    ['type', '"q3.csv"', false],
    ['zoom', '(340, 216) – (940, 584)', false],
    ['key', '"ctrl+s"', false],
    ['computer', 'click, screenshot', true],
  ])
})

test('the latest run is the last turn that used the computer, timed from its prompt', () => {
  const entries = [
    entry(0, 'user', 'first'),
    call(1, 'mcp__computer__screenshot', {}),
    entry(10, 'user', 'again'),
    call(12, 'mcp__computer__screenshot', {}),
    call(13, 'mcp__computer__left_click', { coordinate: [1, 2] }),
    entry(20, 'user', 'no computer'),
  ]
  const run = latestRun(entries)
  expect(run.steps.map((step) => step.index)).toEqual([12, 13])
  expect(clock(run.steps[1].time_ms, run.began)).toBe('0:03')
  expect(latestRun([entry(0, 'user', 'none')]).steps).toEqual([])
})

test('the format is the workspace’s choice, else the agent’s', () => {
  expect(profileOf(null, 'claude')).toBe('claude')
  expect(profileOf(null, 'codex')).toBe('openai')
  expect(profileOf(null, 'gemini')).toBe('gemini')
  expect(profileOf(null, 'opencode')).toBe('agnostic')
  expect(profileOf('agnostic', 'claude')).toBe('agnostic')
})

test('keys on the live view are typed as text or pressed as a combination', () => {
  const key = (key: string, held: Partial<KeyboardEvent> = {}) =>
    keyInput({ key, ctrlKey: false, altKey: false, metaKey: false, shiftKey: false, ...held })
  expect(key('a')).toEqual({ kind: 'text', text: 'a' })
  expect(key('A', { shiftKey: true })).toEqual({ kind: 'text', text: 'A' })
  expect(key('Enter')).toEqual({ kind: 'keys', keys: 'Enter' })
  expect(key('S', { ctrlKey: true, shiftKey: true })).toEqual({ kind: 'keys', keys: 'ctrl+s' })
  expect(key('Tab', { shiftKey: true })).toEqual({ kind: 'keys', keys: 'shift+Tab' })
  expect(key(' ', { ctrlKey: true })).toEqual({ kind: 'keys', keys: 'ctrl+space' })
  expect(key('Shift')).toBeNull()
})
