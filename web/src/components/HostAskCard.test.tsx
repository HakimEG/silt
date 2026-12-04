import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { HostAskView } from '../api'
import { HostAskCard } from './Sandbox'

const ASK: HostAskView = {
  id: 3,
  thread: 't1',
  agent: 'Claude',
  why: 'check the export',
  created_ms: 0,
  apps: [
    { class: 'Ledger', windows: ['Ledger — q3.ledger'], asked: true, never: false, hash: 'aaaa1111' },
    { class: 'Nautilus', windows: [], asked: false, never: false, hash: 'bbbb2222' },
    { class: 'Alacritty', windows: ['~'], asked: false, never: true, hash: null },
  ],
}

let posted: unknown[] = []

beforeEach(() => {
  posted = []
  vi.stubGlobal(
    'fetch',
    vi.fn(async (_url: string, init?: RequestInit) => {
      if (init?.body) posted.push(JSON.parse(String(init.body)))
      return new Response('{"ok":true,"data":"granted"}', { status: 200, headers: { 'Content-Type': 'application/json' } })
    }),
  )
})

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

function show(ask: HostAskView) {
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <HostAskCard ask={ask} first />
    </QueryClientProvider>,
  )
}

test('the apps the agent asked for start chosen, and a terminal never can be', () => {
  show(ASK)
  expect(screen.getByText('Claude asks to use your screen')).toBeTruthy()
  expect((screen.getByRole('checkbox', { name: /Ledger/ }) as HTMLInputElement).checked).toBe(true)
  expect((screen.getByRole('checkbox', { name: /Nautilus/ }) as HTMLInputElement).checked).toBe(false)
  const terminal = screen.getByRole('checkbox', { name: /Alacritty/ }) as HTMLInputElement
  expect(terminal.disabled).toBe(true)
  expect(screen.getByText(/Never: an agent can't drive a terminal or Silt/)).toBeTruthy()
  expect(screen.getByRole('button', { name: /Allow Ledger for this run/ })).toBeTruthy()
})

test('allowing sends each chosen app with the hash its card showed', async () => {
  show(ASK)
  fireEvent.click(screen.getByRole('checkbox', { name: /Nautilus/ }))
  fireEvent.click(screen.getByRole('button', { name: /Allow 2 apps for this run/ }))
  await vi.waitFor(() => expect(posted).toHaveLength(1))
  expect(posted[0]).toEqual({
    grant: [
      { app: 'Ledger', hash: 'aaaa1111' },
      { app: 'Nautilus', hash: 'bbbb2222' },
    ],
  })
})

test('rejecting grants nothing', async () => {
  show(ASK)
  fireEvent.click(screen.getByRole('button', { name: 'Reject' }))
  await vi.waitFor(() => expect(posted).toEqual([{ grant: [] }]))
})

test('with nothing chosen there is nothing to allow', () => {
  show({ ...ASK, apps: ASK.apps.map((app) => ({ ...app, asked: false })) })
  expect((screen.getByRole('button', { name: /Allow/ }) as HTMLButtonElement).disabled).toBe(true)
})
