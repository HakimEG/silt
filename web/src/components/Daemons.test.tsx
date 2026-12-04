import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, test, vi } from 'vitest'
import { type DaemonView, api } from '../api'
import { DaemonsSettings } from './Daemons'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

const VIEW: DaemonView = {
  version: '0.0.1 (8ce8011)',
  exe: '/home/me/.cargo/bin/silt',
  started_ms: Date.now() - 3 * 3_600_000,
  replaced: false,
  installed: null,
  working: 0,
  restart_waiting: false,
  log: '/home/me/.local/share/silt/daemon.log',
}

function shown() {
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={queries}>
      <DaemonsSettings />
    </QueryClientProvider>,
  )
}

test('an idle daemon restarts at once', async () => {
  vi.spyOn(api, 'daemon').mockResolvedValue(VIEW)
  const restart = vi.spyOn(api, 'restartDaemon').mockResolvedValue(null)
  shown()
  expect(await screen.findByText(/up 3h/)).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Restart' }))
  expect(restart).toHaveBeenCalledWith(false)
  expect(await screen.findByText(/The daemon is restarting/)).toBeTruthy()
})

test('a daemon an install replaced says so, and asks before ending its agents’ turns', async () => {
  vi.spyOn(api, 'daemon').mockResolvedValue({ ...VIEW, replaced: true, installed: '0.0.1 (95b750e)', working: 2 })
  const restart = vi.spyOn(api, 'restartDaemon').mockResolvedValue(null)
  shown()
  expect(await screen.findByText('It still runs the build installed before.')).toBeTruthy()
  expect(screen.getByText('0.0.1 (95b750e)')).toBeTruthy()
  expect(screen.getByText(/ends 2 agents’ turns/)).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Restart now' }))
  expect(restart).toHaveBeenCalledWith(true)
})

test('restarting while agents work asks first, and can be put off', async () => {
  vi.spyOn(api, 'daemon').mockResolvedValue({ ...VIEW, working: 2 })
  const restart = vi.spyOn(api, 'restartDaemon').mockResolvedValue(null)
  shown()
  fireEvent.click(await screen.findByRole('button', { name: 'Restart' }))
  expect(restart).not.toHaveBeenCalled()
  expect(screen.getByRole('button', { name: 'Restart once they finish' })).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
  expect(screen.queryByRole('button', { name: 'Restart now' })).toBeNull()
})

test('a restart waiting for agents can be called off', async () => {
  vi.spyOn(api, 'daemon').mockResolvedValue({ ...VIEW, working: 1, restart_waiting: true })
  const cancel = vi.spyOn(api, 'cancelDaemonRestart').mockResolvedValue(null)
  shown()
  expect(await screen.findByText(/Restarts once its agent finishes its turn/)).toBeTruthy()
  fireEvent.click(screen.getByRole('button', { name: 'Don’t restart' }))
  expect(cancel).toHaveBeenCalled()
})
