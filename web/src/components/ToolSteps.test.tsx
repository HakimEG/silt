import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, render } from '@testing-library/react'
import { afterEach, expect, test } from 'vitest'
import type { HistoryEntry } from '../api'
import { LiveQuestions } from '../liveQuestions'
import { stepsOf } from '../transcript'
import { StepRow } from './ToolSteps'

afterEach(cleanup)

const call = (title: string, kind: string, input: unknown, subject: string | null = null): HistoryEntry =>
  ({
    index: 1,
    thread: 't',
    origin: 'own',
    kind: 'tool_call',
    text: `${title} ${JSON.stringify(input)}`,
    time_ms: 1000,
    rewound: false,
    side: null,
    task: null,
    auto: null,
    tool: { id: 'c1', name: title, kind, subject, detail: null, subagent: null, questions: [] },
  }) as unknown as HistoryEntry

function row(entry: HistoryEntry): string | null {
  const shown = render(
    <QueryClientProvider client={new QueryClient()}>
      <LiveQuestions.Provider value={{ thread: 't', agent: 'An agent', questions: [], awaiting: [], checking: [] }}>
        <StepRow step={stepsOf([entry])[0]!} />
      </LiveQuestions.Provider>
    </QueryClientProvider>,
  )
  return shown.container.textContent
}

test("a call with nothing else to show says its title once, and not what it wasn't given", () => {
  expect(row(call('Read File', 'read', {}))).toBe('Read File')
  expect(row(call("Read file 'src/main.rs'", 'read', null))).toBe("Read file 'src/main.rs'")
  expect(row(call('Editing files', 'edit', null))).toBe('Editing files')
  expect(row(call('cargo test -p silt-acp', 'execute', null))).toBe('cargo test -p silt-acp')
  expect(row(call('read', 'read', {}))).toBe('read')
  expect(row(call('Load skill: review', 'other', { skill: 'review' }))).toBe('Load skill: review {"skill":"review"}')
})

test("a call named by its file alone, as Gemini's reads, shows", () => {
  expect(row(call('src/main.rs', 'read', null))).toBe('src/main.rs')
  expect(row(call('src/main.rs', 'read', null, '/w/src/main.rs'))).toBe('Read /w/src/main.rs')
})
