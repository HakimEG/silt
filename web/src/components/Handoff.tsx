import { useQueryClient } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { api, type HandoffFile, type HandoffView } from '../api'
import { here, progress, sizeOf, useHandoff } from '../handoff'
import { appHref, filePath } from '../permalink'
import { keys, message } from '../query'
import { hosted } from '../served'
import { useActions } from '../shortcuts'
import { Button, cx, toast } from '../ui'

function Mono({ children }: { children: ReactNode }) {
  return <span className="font-mono tabular-nums">{children}</span>
}

function Bar({ percent, tone }: { percent: number; tone: string }) {
  return (
    <div role="progressbar" aria-valuenow={percent} className="h-1 w-full overflow-hidden rounded-full bg-surface-2">
      <div className={cx('h-1', tone)} style={{ width: `${percent}%` }} />
    </div>
  )
}

const percentOf = (part: number, whole: number) => (whole > 0 ? Math.min(100, Math.round((part / whole) * 100)) : 0)

const DOT = 'mt-1.5 inline-block h-1.5 w-1.5 shrink-0 rounded-full'

/** A file of a Hand off: where it is, as a dot, a line and, while it moves, a bar. */
function FileLine({
  thread,
  path,
  size,
  file,
  stopped,
}: {
  thread: string
  path: string
  size: number | null
  file?: HandoffFile
  stopped: boolean
}) {
  let why: { dot: string; line: ReactNode; bar?: ReactNode } | null = null
  if (file) {
    const state = file.state
    if (state.state === 'done') why = { dot: 'bg-ok', line: <span className="text-fg-2">On the server</span> }
    else if (state.state === 'refused')
      why = { dot: 'bg-danger', line: <span className="text-danger">The server refused it: {state.reason}</span> }
    else if (state.state === 'moving')
      why = {
        dot: 'bg-accent',
        line: (
          <span className="text-fg-2">
            Uploading · <Mono>{sizeOf(file.sent)}</Mono> of <Mono>{sizeOf(file.size)}</Mono>
          </span>
        ),
        bar: <Bar percent={percentOf(file.sent, file.size)} tone="bg-accent" />,
      }
    else if (stopped && file.sent > 0)
      why = {
        dot: 'bg-warn',
        line: (
          <span className="text-fg-2">
            Stopped at <Mono>{sizeOf(file.sent)}</Mono> of <Mono>{sizeOf(file.size)}</Mono>
          </span>
        ),
        bar: <Bar percent={percentOf(file.sent, file.size)} tone="bg-warn" />,
      }
    else why = { dot: 'bg-fg-3', line: <span className="text-fg-3">{stopped ? 'Not sent yet' : 'Next'}</span> }
  }
  return (
    <li className="flex flex-col gap-1 text-xs">
      <span className="flex min-w-0 items-baseline gap-2">
        <a className="min-w-0 truncate font-mono text-accent-fg" href={appHref(filePath(thread, path))} title={path}>
          {path}
        </a>
        <span className="ml-auto shrink-0 font-mono text-2xs text-fg-2 tabular-nums">{size === null ? '' : sizeOf(size)}</span>
      </span>
      {why?.bar}
      {why && (
        <span className="flex min-w-0 items-start gap-2">
          <span aria-hidden="true" className={cx(DOT, why.dot)} />
          <span className="min-w-0">{why.line}</span>
        </span>
      )}
    </li>
  )
}

/**
 * Under the rows: this machine's held-back files and Hand off, its progress, why it stopped, and what wasn't kept.
 * Nothing on a server, which holds nothing back.
 */
export function HandoffBody({ thread }: { thread: string }) {
  const handoff = useHandoff(thread)
  const client = useQueryClient()
  const view = handoff.data
  const mine = here(view)
  const run = view?.run ?? null
  const act = (call: (id: string) => Promise<HandoffView>) =>
    call(thread).then(
      (next) => client.setQueryData(keys.handoff(thread), next),
      (failure: unknown) => toast(message(failure), 'danger'),
    )
  const uploading = run?.state === 'uploading'
  const held = mine?.files ?? []
  const left = held.reduce((sum, file) => sum + (file.size ?? 0), 0)
  const sent =
    run && run.state === 'stopped' ? run.files.reduce((sum, file) => sum + (file.state.state === 'done' ? 0 : file.sent), 0) : 0
  useActions(
    !hosted() && held.length > 0 && !uploading
      ? [{ id: 'handoff', label: 'Hand off this thread', run: () => void act(api.handOff) }]
      : uploading
        ? [{ id: 'handoff-stop', label: 'Stop handing off this thread', run: () => void act(api.stopHandoff) }]
        : [],
  )
  if (hosted()) return null
  if (handoff.isError && !view)
    return (
      <p role="alert" className="text-xs leading-normal text-danger">
        Couldn't check what's only here: {message(handoff.error)}. Trying again.
      </p>
    )
  if (!view) return null
  const fileOf = (path: string) => run?.files.find((file) => file.path === path)
  const stopped = run?.state === 'stopped'
  const refused = run?.state === 'done' && held.length > 0
  const [done, size] = run ? progress(run) : [0, 0]
  const shown = uploading ? (run?.files.map((file) => ({ path: file.path, size: file.size })) ?? []) : held
  return (
    <>
      {stopped && run?.error && (
        <p role="alert" className="text-xs leading-normal text-danger">
          Hand off stopped: {run.error}. {sizeOf(done)} of {sizeOf(size)} got there.
        </p>
      )}
      {uploading && (
        <div className="flex flex-col gap-1 text-xs">
          <span className="flex items-baseline gap-2 text-fg-1">
            <span>Handing off</span>
            <span className="ml-auto font-mono text-2xs text-fg-2 tabular-nums">
              {sizeOf(done)} of {sizeOf(size)}
            </span>
          </span>
          <Bar percent={percentOf(done, size)} tone="bg-accent" />
        </div>
      )}
      {shown.length > 0 && (
        <ul className="flex flex-col gap-3">
          {shown.map((file) => (
            <FileLine
              key={file.path}
              thread={thread}
              path={file.path}
              size={file.size}
              file={fileOf(file.path)}
              stopped={stopped}
            />
          ))}
        </ul>
      )}
      {uploading ? (
        <>
          <p className="text-xs leading-normal text-fg-2">
            It goes on if you close this page. Stopped, it picks up where it was.
          </p>
          <Button icon="stop" className="self-start" onClick={() => void act(api.stopHandoff)}>
            Stop
          </Button>
        </>
      ) : held.length > 0 ? (
        <>
          <p className="text-xs leading-normal text-fg-2">
            {refused
              ? 'The rest is on the server. Ask whoever runs the server to raise its limit, then hand off again.'
              : stopped
                ? 'Trying again picks up where it stopped.'
                : "They're too large to upload while the agent works. A machine that resumes this thread leaves them as they are on disk until you hand them off."}
          </p>
          <Button
            variant={refused ? 'secondary' : 'primary'}
            icon={stopped ? 'reload' : 'handoff'}
            className="self-start"
            onClick={() => void act(api.handOff)}
          >
            {refused
              ? `Hand off again · ${sizeOf(left)}`
              : stopped
                ? `Try again · ${sizeOf(Math.max(0, left - sent))} left`
                : `Hand off · ${sizeOf(left)}`}
          </Button>
        </>
      ) : null}
      {run && run.not_kept.length > 0 && (
        <>
          <h3 className="mt-2 font-mono text-2xs tracking-[0.06em] text-fg-2 uppercase">Not kept</h3>
          <ul className="flex flex-col gap-3">
            {run.not_kept.map((path) => (
              <li key={path} className="flex flex-col gap-1 text-xs">
                <a className="min-w-0 truncate font-mono text-accent-fg" href={appHref(filePath(thread, path))} title={path}>
                  {path}
                </a>
                <span className="flex min-w-0 items-start gap-2">
                  <span aria-hidden="true" className={cx(DOT, 'bg-fg-3')} />
                  <span className="min-w-0 text-fg-2">Its held-back version changed or went before it was uploaded.</span>
                </span>
              </li>
            ))}
          </ul>
        </>
      )}
    </>
  )
}

/** On the Changes tab, which opens first: that some files are only on this machine, with the way to which. */
export function OnlyHereNote({ thread, onShow }: { thread: string; onShow: () => void }) {
  const handoff = useHandoff(thread)
  const mine = here(handoff.data)
  if (hosted() || !mine || mine.files.length === 0) return null
  const one = mine.files.length === 1
  return (
    <p role="note" className="mb-4 rounded-md border border-line-subtle px-3 py-2 text-xs text-fg-2">
      {one ? 'One file' : `${mine.files.length} files`} of this thread, {sizeOf(mine.size)}, {one ? 'is' : 'are'} only on this
      machine until you hand {one ? 'it' : 'them'} off.{' '}
      <button type="button" className="text-accent-fg hover:text-fg-1" onClick={onShow}>
        See which
      </button>
    </p>
  )
}
