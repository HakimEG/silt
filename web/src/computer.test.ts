import { expect, test } from 'vitest'
import type { ComputerView, HistoryEntry } from './api'
import {
  clock,
  computerGets,
  computerRule,
  computerSteps,
  keyInput,
  latestRun,
  mayAddComputer,
  profileOf,
  showsComputer,
} from './computer'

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

test('a thread may add computer use where its workspace’s rules allow it, as an org caps them', () => {
  expect(mayAddComputer({})).toBe(false)
  expect(mayAddComputer({ computer: 'virtual' })).toBe(true)
  expect(computerRule({ computer: 'host', max_computer: 'virtual' })).toEqual({ computer: 'virtual', builtin: false })
  expect(mayAddComputer({ computer: 'virtual', max_computer: 'off' })).toBe(false)
  expect(mayAddComputer({ computer_builtin: true })).toBe(true)
  expect(mayAddComputer({ computer_builtin: true, refuse_computer_builtin: true })).toBe(false)
})

test('the Computer tab shows where the thread has computer use or a desktop up, else where the agent used one', () => {
  const view = (allowed: boolean, state: ComputerView['state']) => ({ allowed, state }) as ComputerView
  const used = [entry(0, 'user', 'look'), call(1, 'mcp__computer__screenshot', {})]
  expect(showsComputer(view(false, 'off'), used)).toBe(false)
  expect(showsComputer(view(true, 'off'), [])).toBe(true)
  expect(showsComputer(view(false, 'running'), [])).toBe(true)
  expect(showsComputer(undefined, used)).toBe(true)
  expect(showsComputer(undefined, [])).toBe(false)
})

test('the chip says what the agent gets, in its family’s format', () => {
  expect(computerGets('Claude Code', 'claude', false)).toBe(
    "Claude Code gets the computer tools in Claude's own format, on a virtual desktop in a sandbox of its own.",
  )
  expect(computerGets('', 'agnostic', true)).toContain("The agent gets the computer tools in Silt's own format")
})
