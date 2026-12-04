// Settings › Daemons: what the page shows of the daemon that served it, from
// its view and the restart this page asked for.

import type { DaemonView } from './api'

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR

/** How long a restart may take before the page says the daemon didn't come back. */
export const RESTART_WAIT_MS = 20_000

/** A restart this page asked for, which stops the daemon: the one it stopped, and when. */
export interface AskedRestart {
  from: number
  at: number
}

export type DaemonState = 'loading' | 'running' | 'waiting' | 'restarting' | 'restarted' | 'failed'

/**
 * Where the daemon is, from what it last said and the restart asked for. Its view is kept while it's down, so a
 * new start time is what says it came back.
 */
export function daemonState(view: DaemonView | undefined, asked: AskedRestart | undefined, now: number): DaemonState {
  if (asked) {
    if (view && view.started_ms !== asked.from) return 'restarted'
    return now - asked.at > RESTART_WAIT_MS ? 'failed' : 'restarting'
  }
  if (!view) return 'loading'
  return view.restart_waiting ? 'waiting' : 'running'
}

/** Whether restarting now stops the daemon, rather than waiting for its agents. */
export function stopsAtOnce(view: DaemonView, now: boolean): boolean {
  return now || view.working === 0
}

/** How often to ask: each second while it restarts, more often while agents work or it waits for them. */
export function pollEvery(state: DaemonState, view: DaemonView | undefined): number {
  if (state === 'restarting') return 1000
  return view && (view.working > 0 || view.restart_waiting) ? 5000 : 30_000
}

export function agents(count: number): string {
  return count === 1 ? '1 agent' : `${count} agents`
}

/** How long it has run: `just started`, `up 4m`, `up 3h`, `up 2 days`. */
export function upFor(started: number, now: number): string {
  const ran = Math.max(0, now - started)
  if (ran < MINUTE) return 'just started'
  if (ran < HOUR) return `up ${Math.floor(ran / MINUTE)}m`
  if (ran < DAY) return `up ${Math.floor(ran / HOUR)}h`
  const days = Math.floor(ran / DAY)
  return `up ${days} ${days === 1 ? 'day' : 'days'}`
}
