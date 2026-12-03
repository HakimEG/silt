import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { SeasonalShow } from '../api'
import { untilMidnight, useAway } from '../seasonal'
import { BranchFireworks, SeasonalHat, SeasonalLights, SeasonalTree, SnowDrift, ThreadSnow } from './Seasonal'

function decorations(show: SeasonalShow, snow = true) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      Response.json({
        themes: [],
        problems: [],
        appearance: {
          mode: 'system',
          light: 'nous-light',
          dark: 'nous-dark',
          text: {},
          seasonal: { show, snow },
        },
      }),
    ),
  )
  render(
    <QueryClientProvider client={new QueryClient()}>
      <header className="relative">
        <SeasonalHat />
        <SeasonalLights />
      </header>
      <div className="relative">
        <SnowDrift />
      </div>
      <h2 className="relative">
        <SeasonalTree />
      </h2>
      <div className="relative">
        <ThreadSnow quiet />
      </div>
    </QueryClientProvider>,
  )
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] })
  vi.setSystemTime(new Date(2026, 11, 24, 12))
})

afterEach(() => {
  cleanup()
  vi.useRealTimers()
  vi.unstubAllGlobals()
  delete window.__siltDesktop
  localStorage.clear()
})

test('in December the desktop app hangs lights, puts on the hat and lets snow settle, hidden from screen readers', async () => {
  window.__siltDesktop = {}
  decorations('auto')
  for (const id of ['seasonal-lights', 'seasonal-hat', 'seasonal-drift']) {
    const shown = await screen.findByTestId(id)
    expect(shown.closest('[aria-hidden="true"]')).not.toBeNull()
  }
})

test('a browser never shows them, nor the desktop app when they are off', async () => {
  decorations('always')
  await new Promise((done) => setTimeout(done, 20))
  expect(screen.queryByTestId('seasonal-lights')).toBeNull()
  cleanup()
  window.__siltDesktop = {}
  decorations('off')
  await new Promise((done) => setTimeout(done, 20))
  expect(screen.queryByTestId('seasonal-hat')).toBeNull()
})

test('from 31 December the same places celebrate New Year: streamers, a party hat, confetti and fireworks', async () => {
  vi.setSystemTime(new Date(2027, 0, 2, 12))
  window.__siltDesktop = {}
  decorations('auto')
  for (const id of ['seasonal-streamers', 'seasonal-party-hat', 'seasonal-confetti', 'seasonal-fireworks']) {
    const shown = await screen.findByTestId(id)
    expect(shown.closest('[aria-hidden="true"]')).not.toBeNull()
  }
  expect(screen.queryByTestId('seasonal-lights')).toBeNull()
  expect(screen.queryByTestId('seasonal-tree')).toBeNull()
})

test("the year's tag is dashed until the year begins, and solid after", () => {
  const { container, rerender } = render(<BranchFireworks year={2027} begun={false} />)
  const tag = () => container.querySelector('path[stroke-dasharray]')
  expect(container.textContent).toBe('v2027')
  expect(tag()).not.toBeNull()
  rerender(<BranchFireworks year={2027} begun />)
  expect(tag()).toBeNull()
})

test('in the new year the fireworks go off the first time, and not again', async () => {
  vi.setSystemTime(new Date(2027, 0, 2, 12))
  window.__siltDesktop = {}
  decorations('auto')
  const fireworks = await screen.findByTestId('seasonal-fireworks')
  await waitFor(() => expect(fireworks.querySelector('.silt-burst')).not.toBeNull())
  expect(localStorage.getItem('silt-new-year-burst')).toBe('2027')
  cleanup()
  decorations('auto')
  const again = await screen.findByTestId('seasonal-fireworks')
  await new Promise((done) => setTimeout(done, 20))
  expect(again.querySelector('.silt-burst')).toBeNull()
})

test('on 31 December they wait for local midnight', () => {
  expect(untilMidnight(new Date(2026, 11, 31, 23, 59, 30).getTime())).toBe(30_000)
})

test('at Christmas a quiet thread has a canvas for snow, hidden from screen readers; not with Falling snow off', async () => {
  window.__siltDesktop = {}
  decorations('auto')
  const canvas = await screen.findByTestId('seasonal-thread-snow')
  expect(canvas.getAttribute('aria-hidden')).toBe('true')
  cleanup()
  decorations('auto', false)
  await screen.findByTestId('seasonal-lights')
  await waitFor(() => expect(screen.queryByTestId('seasonal-thread-snow')).toBeNull())
})

test('at New Year no snow falls on a thread', async () => {
  vi.setSystemTime(new Date(2027, 0, 2, 12))
  window.__siltDesktop = {}
  decorations('auto')
  await screen.findByTestId('seasonal-streamers')
  expect(screen.queryByTestId('seasonal-thread-snow')).toBeNull()
})

test('left alone long enough the person is away, and any input brings them back', () => {
  vi.useFakeTimers()
  const { result } = renderHook(() => useAway(1000))
  expect(result.current).toBe(false)
  act(() => vi.advanceTimersByTime(900))
  fireEvent.pointerMove(window)
  act(() => vi.advanceTimersByTime(900))
  expect(result.current).toBe(false)
  act(() => vi.advanceTimersByTime(1200))
  expect(result.current).toBe(true)
  act(() => {
    fireEvent.keyDown(window, { key: 'a' })
  })
  expect(result.current).toBe(false)
})
