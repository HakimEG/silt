// Settings › Storage (ADR 0155): how much the large files' versions kept on
// this machine take of their budget, changing the budget, freeing space now,
// and, on request, what each is kept for.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { type FormEvent, type ReactNode, useState } from 'react'
import { type KeptKind, type KeptPart, type StorageKept, type StorageView, api } from '../api'
import { sizeOf } from '../handoff'
import { useNow } from '../now'
import { keys, message } from '../query'
import { SETTINGS_HEADING } from '../settingsContext'
import { agoWithSuffix } from '../time'
import { Button, EmptyState, Input, Skeleton, Spinner, cx, toast } from '../ui'

const INTRO =
  'Large files’ versions kept on this machine. Over the budget, Silt lets go of those a server has, least recently read first, and fetches one again when it’s needed.'

/** Each kind's dot and words, in the order a file counts under them. */
const KINDS: Record<KeptKind, { dot: string; label: string; why: string }> = {
  held: { dot: 'bg-accent', label: 'Held for Hand off', why: 'Only on this machine until you hand off their threads.' },
  refused: { dot: 'bg-danger', label: 'Refused by the server', why: 'Over the server’s size limit, so only here.' },
  pending: { dot: 'bg-warn', label: 'Not on a server yet', why: 'Waiting to upload, or for the server to confirm it has them.' },
  local: { dot: 'bg-fg-3', label: 'Local only', why: 'In Local only workspaces, or threads no server keeps.' },
  always: {
    dot: 'bg-line-strong',
    label: 'Always kept',
    why: 'Text bases, attachments and artifacts, which are read from here.',
  },
  recent: { dot: 'bg-info', label: 'Read lately', why: 'Read or written in the last hour, or open now. They can go after.' },
  server: { dot: 'bg-ok', label: 'On a server', why: 'Can go when over the budget.' },
}

const GIB = 1024 ** 3

/** A budget in GB as typed: `20`, `0.5`. */
function gb(gib: number): string {
  return `${Number(gib.toFixed(3))} GB`
}

function filesOf(count: number): string {
  return count === 1 ? '1 file' : `${count} files`
}

function Mono({ children }: { children: ReactNode }) {
  return <span className="font-mono tabular-nums">{children}</span>
}

function Head({ meta }: { meta?: string }) {
  return (
    <div className="flex min-h-7 items-center gap-2.5">
      <h2 className={SETTINGS_HEADING}>Storage</h2>
      {meta && <span className="font-mono text-2xs text-fg-2">{meta}</span>}
    </div>
  )
}

/** A typed budget in GiB, or `null` when it isn't one. */
function parseBudget(text: string): number | null {
  const trimmed = text.trim()
  if (!/^\d+(\.\d+)?$|^\.\d+$/.test(trimmed)) return null
  const gib = Number(trimmed)
  return Number.isFinite(gib) ? gib : null
}

export function StorageSettings() {
  const view = useQuery({ queryKey: keys.storage, queryFn: api.storage })
  const [showKept, setShowKept] = useState(false)
  const kept = useQuery({ queryKey: keys.storageKept, queryFn: api.storageKept, enabled: showKept, staleTime: 60_000 })

  if (view.isError && !view.data) {
    return (
      <section aria-label="Storage" className="flex flex-col gap-3.5">
        <Head />
        <p className="text-sm text-fg-2">{INTRO}</p>
        <div className="flex flex-col gap-1.5 rounded-md bg-danger-tint px-4 py-3 text-sm" role="alert">
          <span className="font-medium text-danger">Couldn’t read this machine’s store</span>
          <span className="text-fg-1">{message(view.error)}. Eviction still runs on its own.</span>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="primary" onClick={() => void view.refetch()}>
            Retry
          </Button>
        </div>
      </section>
    )
  }

  if (!view.data) {
    return (
      <section aria-label="Storage" className="flex flex-col gap-3.5" aria-busy="true">
        <Head meta="reading the store…" />
        <p className="text-sm text-fg-2">{INTRO}</p>
        <div className="flex flex-col gap-2.5 rounded-md border border-line bg-elevated px-4 py-3.5">
          <Skeleton className="h-4 w-40" />
          <Skeleton className="h-2 w-full" />
          <Skeleton className="h-3 w-32" />
        </div>
      </section>
    )
  }

  const storage = view.data
  return (
    <section aria-label="Storage" className="flex flex-col gap-3.5">
      <Head />
      <p className="text-sm text-fg-2">{INTRO}</p>
      {storage.files === 0 ? (
        <EmptyState title="No large files kept yet">
          Versions of binaries and large files show here once a thread records them.
        </EmptyState>
      ) : (
        <Use storage={storage} kept={kept.data} />
      )}
      <BudgetForm storage={storage} />
      {storage.files > 0 && (
        <div className="flex flex-col gap-2" data-testid="storage-kept">
          <h3 className="text-sm font-medium text-fg-1">What’s kept</h3>
          {!showKept ? (
            <div>
              <Button onClick={() => setShowKept(true)}>Show what’s kept</Button>
            </div>
          ) : kept.isError && !kept.data ? (
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <span role="alert" className="text-danger">
                Couldn’t tell what’s kept: {message(kept.error)}
              </span>
              <Button size="sm" onClick={() => void kept.refetch()}>
                Retry
              </Button>
            </div>
          ) : !kept.data ? (
            <KeptLoading />
          ) : (
            <Kept kept={kept.data} />
          )}
        </div>
      )}
    </section>
  )
}

/** The use against the budget, the bar, Free space now and the last check. */
function Use({ storage, kept }: { storage: StorageView; kept?: StorageKept }) {
  const queries = useQueryClient()
  const now = useNow()
  const [freeing, setFreeing] = useState(false)
  const over = storage.used > storage.budget
  const server = kept?.parts.find((part) => part.kind === 'server')?.bytes ?? 0
  // Without the breakdown, whether anything can go is found out by trying.
  const stuck = over && kept !== undefined && server === 0
  const free = () => {
    setFreeing(true)
    api.evict().then(
      (evicted) => {
        setFreeing(false)
        void queries.invalidateQueries({ queryKey: keys.storage })
        toast(
          evicted.blobs > 0
            ? `Freed ${sizeOf(evicted.bytes)} (${filesOf(evicted.blobs)})`
            : 'Nothing on a server can go now: the rest is held, not uploaded or read lately.',
          'ok',
        )
      },
      (failure: unknown) => {
        setFreeing(false)
        toast(message(failure), 'danger')
      },
    )
  }
  const checked = storage.checked
  return (
    <div
      className="flex flex-col gap-2.5 rounded-md border border-line bg-elevated px-4 py-3.5 text-sm"
      data-testid="storage-use"
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5">
        <span className="font-medium">
          <Mono>{sizeOf(storage.used)}</Mono> of <Mono>{gb(storage.budget_gib)}</Mono>
        </span>
        <span className={cx('text-2xs', over ? 'text-danger' : 'text-fg-3')}>
          {over
            ? `${sizeOf(storage.used - storage.budget)} over`
            : `${Math.round((storage.used / Math.max(1, storage.budget)) * 100)}%`}
        </span>
        <span className="flex-1" />
        {freeing ? (
          <Button disabled>
            <Spinner />
            Freeing space…
          </Button>
        ) : (
          over && !stuck && <Button onClick={free}>Free space now</Button>
        )}
      </div>
      <Bar storage={storage} parts={kept?.parts} />
      {stuck && (
        <div className="flex items-start gap-2 rounded-md bg-warn-tint px-3 py-2 text-xs text-fg-1" role="status">
          Nothing more can go now: the rest isn’t on a server. Hand off the threads holding files back, or raise the budget.
        </div>
      )}
      {checked && (
        <span className="text-2xs text-fg-3">
          Checked {agoWithSuffix(checked.at_ms, now)}
          {checked.freed > 0 && ` · freed ${sizeOf(checked.freed)}`}
          {checked.next_ms !== null && ` · next in ${until(checked.next_ms, now)}`}
        </span>
      )}
    </div>
  )
}

/** How long until `ms`: `4h`, `35m`, or `a moment`. */
function until(ms: number, now: number): string {
  const left = ms - now
  if (left < 60_000) return 'a moment'
  if (left < 3_600_000) return `${Math.floor(left / 60_000)}m`
  return `${Math.floor(left / 3_600_000)}h`
}

/** The use as a bar, split by what it's kept for once that's known, with a mark at the budget when over it. */
function Bar({ storage, parts }: { storage: StorageView; parts?: KeptPart[] }) {
  const scale = Math.max(storage.used, storage.budget, 1)
  const over = storage.used > storage.budget
  const pieces = parts ?? [{ kind: null, bytes: storage.used, files: storage.files }]
  return (
    <div
      role="img"
      aria-label={`${sizeOf(storage.used)} of ${gb(storage.budget_gib)}`}
      className="relative my-1"
      data-testid="storage-bar"
    >
      <div className="flex h-2 overflow-hidden rounded-full bg-surface-2">
        {pieces
          .filter((part) => part.bytes > 0)
          .map((part, index) => (
            <span
              key={part.kind ?? 'used'}
              className={cx(
                'h-full',
                part.kind ? KINDS[part.kind].dot : over ? 'bg-danger' : 'bg-accent',
                index > 0 && 'border-l border-elevated',
              )}
              style={{ width: `${(part.bytes / scale) * 100}%` }}
            />
          ))}
      </div>
      {over && (
        <span
          aria-hidden="true"
          title="budget"
          className="absolute w-0.5 rounded-full bg-fg-1"
          style={{ top: -4, bottom: -4, left: `calc(${(storage.budget / scale) * 100}% - 1px)` }}
        />
      )}
    </div>
  )
}

function BudgetForm({ storage }: { storage: StorageView }) {
  const queries = useQueryClient()
  const [draft, setDraft] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const shown = draft ?? String(Number(storage.budget_gib.toFixed(3)))
  const typed = draft === null ? null : parseBudget(draft)
  const changed = draft !== null && typed !== storage.budget_gib
  const invalid = draft !== null && typed === null
  const save = (event: FormEvent) => {
    event.preventDefault()
    if (typed === null || !changed) return
    setSaving(true)
    api.setStorageBudget(typed).then(
      (next) => {
        setSaving(false)
        setDraft(null)
        queries.setQueryData(keys.storage, next)
        toast(`Budget saved: ${gb(typed)}`, 'ok')
      },
      (failure: unknown) => {
        setSaving(false)
        toast(message(failure), 'danger')
      },
    )
  }
  const overBy = typed !== null && changed ? storage.used - typed * GIB : 0
  return (
    <form className="flex flex-col gap-1.5 text-sm" onSubmit={save}>
      <label htmlFor="storage-budget" className="font-medium">
        Budget
      </label>
      <span className="text-xs text-fg-2">How much these files may take before Silt lets some go.</span>
      <span className="flex items-center gap-1.5">
        <Input
          id="storage-budget"
          aria-label="budget in GB"
          aria-invalid={invalid || undefined}
          inputMode="decimal"
          value={shown}
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Escape') setDraft(null)
          }}
          className={cx('w-24 font-mono text-xs tabular-nums', invalid && 'border-danger')}
        />
        <span className="text-xs text-fg-2">GB</span>
        <Button type="submit" variant={changed && !invalid ? 'primary' : 'secondary'} disabled={!changed || invalid || saving}>
          Save
        </Button>
        {draft !== null && (
          <Button variant="ghost" onClick={() => setDraft(null)}>
            Cancel
          </Button>
        )}
      </span>
      {invalid && (
        <span className="text-xs text-danger">
          A number of GB, such as <Mono>20</Mono> or <Mono>0.5</Mono>.
        </span>
      )}
      {!invalid && overBy > 0 && (
        <span className="text-xs text-fg-2">
          At <Mono>{gb(typed ?? 0)}</Mono>, what’s kept is <Mono>{sizeOf(overBy)}</Mono> over: what a server has of it goes at the
          next check, or now with Free space now.
        </span>
      )}
    </form>
  )
}

function KeptLoading() {
  return (
    <ul className="overflow-hidden rounded-md border border-line bg-elevated" aria-busy="true" aria-label="reading what's kept">
      {[0, 1, 2, 3].map((index) => (
        <li key={index} className="flex flex-col gap-1.5 border-b border-line-subtle px-4 py-3 last:border-b-0">
          <Skeleton className="h-4 w-40" />
          <Skeleton className="h-3 w-full" />
        </li>
      ))}
    </ul>
  )
}

function Kept({ kept }: { kept: StorageKept }) {
  return (
    <>
      <ul className="overflow-hidden rounded-md border border-line bg-elevated">
        {kept.parts.map((part) => {
          const kind = KINDS[part.kind]
          return (
            <li
              key={part.kind}
              data-kind={part.kind}
              className="flex items-start gap-2.5 border-b border-line-subtle px-4 py-2.5 text-sm last:border-b-0"
            >
              <span aria-hidden="true" className={cx('mt-[7px] inline-block h-1.5 w-1.5 shrink-0 rounded-full', kind.dot)} />
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="font-medium">{kind.label}</span>
                <span className="text-xs text-fg-2">{kind.why}</span>
                {part.kind === 'held' && kept.held.length > 0 && (
                  <ul className="mt-1.5 flex flex-col gap-1">
                    {kept.held.map((thread) => (
                      <li key={thread.thread} className="flex min-w-0 items-baseline gap-2 text-xs">
                        <Link
                          to="/t/$id"
                          params={{ id: thread.thread }}
                          className="min-w-0 truncate text-accent-fg hover:underline"
                        >
                          {thread.title ?? thread.thread.slice(0, 12)}
                        </Link>
                        <span className="shrink-0 text-fg-3">{filesOf(thread.files)}</span>
                        <span className="ml-auto shrink-0 font-mono text-2xs text-fg-2 tabular-nums">{sizeOf(thread.bytes)}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </span>
              <span className="flex shrink-0 flex-col items-end font-mono text-2xs text-fg-2 tabular-nums">
                <span className="text-xs text-fg-1">{sizeOf(part.bytes)}</span>
                <span>{filesOf(part.files)}</span>
              </span>
            </li>
          )
        })}
      </ul>
      <p className="text-xs text-fg-2">
        Not counted:{' '}
        {kept.adopted_files > 0 && (
          <>
            <Mono>{kept.adopted_files}</Mono> {kept.adopted_files === 1 ? 'file' : 'files'} adopted in place (
            <Mono>{sizeOf(kept.adopted_bytes)}</Mono>), read from your working trees, and{' '}
          </>
        )}
        small versions kept in Silt’s database.
      </p>
    </>
  )
}
