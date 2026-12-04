import { describe, expect, it } from 'vitest'
import type { DaemonView } from './api'
import { RESTART_WAIT_MS, daemonState, pollEvery, stopsAtOnce, upFor } from './daemons'

const HOUR = 3_600_000

const view = (over: Partial<DaemonView>): DaemonView => ({
  version: '0.0.1 (95b750e)',
  exe: '/home/me/.cargo/bin/silt',
  started_ms: 1_000,
  replaced: false,
  installed: null,
  working: 0,
  restart_waiting: false,
  log: '/home/me/.local/share/silt/daemon.log',
  ...over,
})

describe('daemons', () => {
  it('says a daemon runs, or waits for its agents to restart', () => {
    expect(daemonState(undefined, undefined, 0)).toBe('loading')
    expect(daemonState(view({}), undefined, 0)).toBe('running')
    expect(daemonState(view({ restart_waiting: true, working: 2 }), undefined, 0)).toBe('waiting')
  })

  it('knows a restart came back by the new start time, and gives up after a while', () => {
    const asked = { from: 1_000, at: 50_000 }
    expect(daemonState(view({}), asked, 52_000)).toBe('restarting')
    expect(daemonState(view({ started_ms: 51_000 }), asked, 52_000)).toBe('restarted')
    expect(daemonState(view({}), asked, 50_000 + RESTART_WAIT_MS + 1)).toBe('failed')
  })

  it('stops at once only when no agent works in it or when asked to', () => {
    expect(stopsAtOnce(view({}), false)).toBe(true)
    expect(stopsAtOnce(view({ working: 2 }), false)).toBe(false)
    expect(stopsAtOnce(view({ working: 2 }), true)).toBe(true)
  })

  it('asks more often while something moves', () => {
    expect(pollEvery('restarting', view({}))).toBe(1000)
    expect(pollEvery('running', view({ working: 1 }))).toBe(5000)
    expect(pollEvery('running', view({}))).toBe(30_000)
  })

  it('says how long it has run', () => {
    expect(upFor(0, 10_000)).toBe('just started')
    expect(upFor(0, 3 * HOUR)).toBe('up 3h')
    expect(upFor(0, 25 * HOUR)).toBe('up 1 day')
    expect(upFor(0, 3 * 24 * HOUR)).toBe('up 3 days')
  })
})
