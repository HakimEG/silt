import { useQuery } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { api, type HandoffRun, type HandoffView, type OnlyOn } from './api'
import { keys } from './query'
import { hosted } from './served'
import { useNow } from './now'
import { ago } from './time'

/** A large file's size, as `412 MB` or `1.2 GB`: a list of them reads better without the decimals of smaller ones. */
export function sizeOf(bytes: number): string {
  const units = ['B', 'KB', 'MB']
  for (const [step, unit] of units.entries()) {
    if (bytes < 1024 ** (step + 1)) return `${Math.round(bytes / 1024 ** step)} ${unit}`
  }
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`
}

function filesOf(count: number): string {
  return count === 1 ? '1 file' : `${count} files`
}

/** The thread's Handoff section (ADR 0146): asked often while a Hand off runs, or while files wait on a machine. */
export function useHandoff(thread: string) {
  return useQuery({
    queryKey: keys.handoff(thread),
    queryFn: () => api.handoff(thread),
    refetchInterval: (query) => {
      const view = query.state.data
      if (view?.run?.state === 'uploading') return 1_000
      return view?.only_on.some((only) => only.files.length > 0) ? 5_000 : 30_000
    },
    retry: false,
  })
}

export const here = (view: HandoffView | undefined) => view?.only_on.find((only) => only.here)

function summary(only: OnlyOn): string {
  return `${filesOf(only.files.length)} · ${sizeOf(only.size)}`
}

/** The section's rows: what's only on this machine, what's only on others, and when the last Hand off finished. */
export function useHandoffRows(thread: string): [ReactNode, ReactNode][] {
  const handoff = useHandoff(thread)
  const now = useNow()
  const view = handoff.data
  const rows: [ReactNode, ReactNode][] = []
  const elsewhere = view?.only_on.some((only) => !only.here && only.files.length > 0) ?? false
  const mine = here(view)
  // Where another machine holds files, "nothing" here says less than its row does. With no server, the thread has
  // nothing of its own to hand off: all of it is only here.
  const unsynced = handoff.isSuccess && !mine
  if (!hosted() && !unsynced && !(elsewhere && mine?.files.length === 0)) {
    rows.push([
      'Only here',
      handoff.isPending ? (
        <span className="animate-pulse text-fg-3">checking…</span>
      ) : !mine ? (
        <span className="text-fg-3">unknown</span>
      ) : mine.files.length === 0 ? (
        <>
          nothing <span className="font-sans text-fg-2">· all of it is on the server</span>
        </>
      ) : (
        summary(mine)
      ),
    ])
    const run = view?.run
    if (run?.state === 'done' && run.ended_ms !== null) {
      const [, size] = progress(run)
      rows.push([
        'Handed off',
        <>
          <span data-volatile>{ago(run.ended_ms, now)}</span>
          {run.files.length > 0 && (
            <span className="font-sans text-fg-2">
              {' '}
              · {filesOf(run.files.length)}, {sizeOf(size)}
            </span>
          )}
        </>,
      ])
    }
  }
  for (const only of view?.only_on.filter((only) => !only.here) ?? []) {
    const machine = only.device ?? 'another machine'
    rows.push([
      'Not here',
      <>
        {summary(only)}{' '}
        <span className="font-sans text-fg-2">
          · {only.handing_off ? `${machine} is handing them off` : `only on ${machine}`}
        </span>
      </>,
    ])
  }
  return rows
}

export function progress(run: HandoffRun): [number, number] {
  return run.files.reduce(([sent, size], file) => [sent + file.sent, size + file.size], [0, 0])
}
