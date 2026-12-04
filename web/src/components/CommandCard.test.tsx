import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, test } from 'vitest'
import type { HistoryEntry } from '../api'
import { stepsOf } from '../transcript'
import { CommandCard } from './ToolSteps'

afterEach(cleanup)

const call = (title: string, subject: string | null): HistoryEntry =>
  ({
    index: 1,
    thread: 't',
    origin: 'own',
    kind: 'tool_call',
    text: `${title} {}`,
    time_ms: Date.now(),
    rewound: false,
    side: null,
    task: null,
    auto: null,
    tool: { id: 'c1', name: title, kind: 'execute', subject, detail: null, subagent: null, questions: [] },
  }) as unknown as HistoryEntry

function shown(entries: HistoryEntry[]) {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <CommandCard step={stepsOf(entries)[0]!} running />
    </QueryClientProvider>,
  )
}

test('a command the agent is still writing says so, rather than its placeholder title', () => {
  shown([call('Terminal', null)])
  expect(screen.getByText('Writing a command')).toBeTruthy()
  expect(screen.getByText(/^writing/)).toBeTruthy()
  expect(screen.queryByText(/Terminal/)).toBeNull()
  fireEvent.click(screen.getByRole('button'))
  expect(screen.queryByText('$')).toBeNull()
})

test('once its command is written, the call shows it running', () => {
  shown([call('Terminal', null), { ...call('Get-ChildItem', 'Get-ChildItem -Recurse'), index: 2 }])
  expect(screen.getByText('Get-ChildItem -Recurse')).toBeTruthy()
  expect(screen.getByText(/^running/)).toBeTruthy()
  expect(screen.queryByText('Writing a command')).toBeNull()
})
