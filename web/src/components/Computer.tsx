// A thread's Computer tab (ADR 0161): its virtual desktop live, the person
// taking it over and handing it back, stopping it, and the agent's steps on it.

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { type KeyboardEvent, type PointerEvent, type WheelEvent, useEffect, useRef, useState } from 'react'
import {
  api,
  type ComputerControl,
  type ComputerInput,
  type ComputerView,
  type HistoryEntry,
  type HostDrivingView,
  type PointerButton,
} from '../api'
import { clock, keyInput, latestRun, profileName, profileOf } from '../computer'
import { keys } from '../query'
import { agentName } from '../rules'
import { hosted } from '../served'
import { Button, Icon, KeyValue, Spinner, cx, toast } from '../ui'

function useControl(thread: string) {
  const queries = useQueryClient()
  return useMutation({
    mutationFn: (control: ComputerControl) => api.computerControl(thread, control),
    onSettled: async () => {
      await queries.invalidateQueries({ queryKey: keys.computer(thread) })
      await queries.invalidateQueries({ queryKey: keys.hostDesktop(thread) })
    },
    onError: (error) => toast(error instanceof Error ? error.message : String(error), 'danger'),
  })
}

const STOP = (
  <svg aria-hidden="true" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" className="h-3.5 w-3.5">
    <rect x="4" y="4" width="8" height="8" rx="1" />
  </svg>
)

/** The tab's label: Computer, with a pulse while the desktop runs. */
export function ComputerTabLabel({ view }: { view: ComputerView | undefined }) {
  return (
    <>
      Computer
      {view?.state === 'running' && (
        <span aria-hidden="true" className="h-1.5 w-1.5 animate-pulse rounded-full bg-accent motion-reduce:animate-none" />
      )}
    </>
  )
}

/** The thread's agent on the person's own desktop, when the person granted it apps there (ADR 0161). */
function useHostDriving(thread: string): HostDrivingView | null {
  const host = useQuery({
    queryKey: keys.hostDesktop(thread),
    queryFn: () => api.hostDesktop(thread),
    enabled: !hosted(),
    refetchInterval: 30_000,
  })
  return host.data?.driving ?? null
}

/** What the agent may reach on the person's desktop, and how to take it back. */
function HostSection({ driving }: { driving: HostDrivingView | null }) {
  if (!driving) return null
  return (
    <Section title="Your desktop">
      <KeyValue
        rows={[
          ['Apps', `${driving.apps.join(', ')} · this run only`],
          ['Other windows', 'black in its screenshots, and refuse its input'],
          ['Take it back', 'Stop, or hold Esc for a second'],
        ]}
      />
    </Section>
  )
}

/** Under the tabs while the desktop starts or runs: who has it, and the controls. */
export function ComputerToolbar({
  thread,
  view,
  agent,
  working,
}: {
  thread: string
  view: ComputerView | undefined
  agent: string
  working: boolean
}) {
  const control = useControl(thread)
  const driving = useHostDriving(thread)
  const virtual = view?.state === 'running' || view?.state === 'starting'
  if (!view || (!virtual && !driving)) return null
  const stop = (
    <Button
      variant="danger"
      disabled={control.isPending}
      onClick={() => control.mutate('stop')}
      title="Stops the desktop and every program on it"
    >
      {STOP}
      Stop
    </Button>
  )
  return (
    <div
      role="toolbar"
      aria-label="the computer"
      className="flex min-h-10 flex-wrap items-center gap-2 border-b border-line-subtle px-4 py-1 text-xs text-fg-2"
    >
      {!virtual ? (
        <span
          role="status"
          className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-warn bg-warn-tint px-2 py-0.5 text-xs text-fg-1"
        >
          <span aria-hidden="true" className="inline-block h-1.5 w-1.5 shrink-0 rounded-full bg-warn" />
          {agent} is using your desktop
        </span>
      ) : view.state === 'starting' ? (
        <span
          role="status"
          className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-line bg-surface-1 px-2 py-0.5 text-xs text-fg-1"
        >
          <Spinner />
          Starting the desktop
        </span>
      ) : view.taken_over ? (
        <span
          role="status"
          className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-warn bg-warn-tint px-2 py-0.5 text-xs text-fg-1"
        >
          <span aria-hidden="true" className="inline-block h-1.5 w-1.5 shrink-0 rounded-full bg-warn" />
          You have it · {agent} waits
        </span>
      ) : (
        <span
          role="status"
          className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-accent/40 bg-accent-tint px-2 py-0.5 text-xs text-fg-1"
        >
          <span
            aria-hidden="true"
            className={cx('h-1.5 w-1.5 rounded-full bg-accent', working && 'animate-pulse motion-reduce:animate-none')}
          />
          {working ? `${agent} is using it` : `Ready for ${agent}`}
        </span>
      )}
      <span className="ml-auto flex items-center gap-1.5">
        {view.state === 'running' &&
          (view.taken_over ? (
            <Button variant="primary" disabled={control.isPending} onClick={() => control.mutate('return_control')}>
              <Icon name="playSolid" className="h-3.5 w-3.5" />
              Return control
            </Button>
          ) : (
            <Button
              disabled={control.isPending}
              onClick={() => control.mutate('take_over')}
              title={`Your mouse and keys go to the desktop; ${agent}'s wait`}
            >
              <Icon name="pause" className="h-3.5 w-3.5" />
              Take over
            </Button>
          ))}
        {stop}
      </span>
    </div>
  )
}

/** The desktop's screen, polled, taking the person's mouse and keys while they have it. */
function LiveView({ thread, view, agent }: { thread: string; view: ComputerView; agent: string }) {
  const [frame, setFrame] = useState<string | null>(null)
  const [failed, setFailed] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    let stopped = false
    let shown: string | null = null
    let timer: ReturnType<typeof setTimeout> | undefined
    const next = async () => {
      try {
        const url = URL.createObjectURL(await api.computerFrame(thread))
        if (stopped) return URL.revokeObjectURL(url)
        if (shown) URL.revokeObjectURL(shown)
        shown = url
        setFrame(url)
        setFailed(false)
      } catch {
        if (!stopped) setFailed(true)
      }
      if (!stopped) timer = setTimeout(() => void next(), document.hidden ? 2000 : 400)
    }
    void next()
    return () => {
      stopped = true
      clearTimeout(timer)
      if (shown) URL.revokeObjectURL(shown)
    }
  }, [thread])
  useEffect(() => {
    if (view.taken_over) box.current?.focus()
  }, [view.taken_over])

  const send = (input: ComputerInput) =>
    void api
      .computerInput(thread, input)
      .catch((error: unknown) => toast(error instanceof Error ? error.message : String(error), 'danger'))
  const at = (event: { clientX: number; clientY: number }) => {
    const rect = box.current?.getBoundingClientRect()
    if (!rect || rect.width === 0) return { x: 0, y: 0 }
    return {
      x: Math.round(((event.clientX - rect.left) * view.width) / rect.width),
      y: Math.round(((event.clientY - rect.top) * view.height) / rect.height),
    }
  }
  const buttonOf = (event: PointerEvent): PointerButton => (event.button === 2 ? 'right' : event.button === 1 ? 'middle' : 'left')
  const held = useRef(false)
  const moving = useRef<number | null>(null)
  const taking = view.taken_over
  const handlers = taking
    ? {
        tabIndex: 0,
        onContextMenu: (event: React.MouseEvent) => event.preventDefault(),
        onPointerDown: (event: PointerEvent) => {
          event.preventDefault()
          box.current?.focus()
          event.currentTarget.setPointerCapture(event.pointerId)
          held.current = true
          send({ kind: 'press', ...at(event), button: buttonOf(event) })
        },
        onPointerUp: (event: PointerEvent) => {
          held.current = false
          send({ kind: 'release', ...at(event), button: buttonOf(event) })
        },
        onPointerMove: (event: PointerEvent) => {
          if (!held.current || moving.current !== null) return
          const point = at(event)
          moving.current = requestAnimationFrame(() => {
            moving.current = null
            send({ kind: 'move', ...point })
          })
        },
        onWheel: (event: WheelEvent) => {
          const notches = (delta: number) => (delta === 0 ? 0 : Math.sign(delta) * Math.max(1, Math.round(Math.abs(delta) / 100)))
          send({ kind: 'wheel', ...at(event), dx: notches(event.deltaX), dy: notches(event.deltaY) })
        },
        onKeyDown: (event: KeyboardEvent) => {
          const input = keyInput(event.nativeEvent)
          if (!input) return
          event.preventDefault()
          event.stopPropagation()
          send(input)
        },
      }
    : {}

  return (
    <figure className="flex flex-col gap-1.5">
      <div
        ref={box}
        role={taking ? 'application' : 'img'}
        aria-label={taking ? 'The desktop: your mouse and keys go to it' : `The desktop ${agent} uses, live`}
        className={cx(
          'relative w-full overflow-hidden rounded-md border bg-surface-1 outline-none',
          taking
            ? 'cursor-default border-accent shadow-[0_0_0_1px_var(--accent)] focus-visible:shadow-[0_0_0_2px_var(--accent)]'
            : 'border-line',
        )}
        style={{ aspectRatio: `${view.width || 1280} / ${view.height || 800}` }}
        {...handlers}
      >
        {frame ? (
          <img src={frame} alt="" draggable={false} className="block h-full w-full select-none" />
        ) : (
          <span aria-busy="true" className="block h-full w-full animate-pulse bg-surface-2" />
        )}
        {taking && (
          <span className="pointer-events-none absolute inset-x-0 top-0 flex items-center gap-1.5 bg-accent px-2 py-1 text-2xs text-on-accent">
            <Icon name="keyboard" className="h-3 w-3 shrink-0" />
            Your mouse and keys go to the desktop. {agent}'s are refused until you return control.
          </span>
        )}
      </div>
      <figcaption className="text-2xs text-fg-3">
        <span className="text-fg-2">Virtual desktop · </span>
        {view.width}×{view.height} · {failed ? 'the screen didn’t load' : taking ? 'you have control' : 'live'}
      </figcaption>
    </figure>
  )
}

function Section({ title, aside, children }: { title: string; aside?: React.ReactNode; children: React.ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col gap-2">
      <h2 className="flex items-center font-mono text-2xs tracking-[0.06em] text-fg-2 uppercase">
        {title}
        {aside && <span className="ml-auto font-sans text-xs tracking-normal normal-case">{aside}</span>}
      </h2>
      {children}
    </section>
  )
}

function Actions({ entries }: { entries: HistoryEntry[] }) {
  const { steps, began } = latestRun(entries)
  if (steps.length === 0) return null
  return (
    <Section title="Actions" aside={`${steps.length} in this run`}>
      <ol className="flex flex-col gap-1 text-xs">
        {steps.map((step) => (
          <li key={step.index} className="flex gap-x-2">
            <span className="w-11 shrink-0 font-mono text-2xs text-fg-3">{clock(step.time_ms, began)}</span>
            <span className="min-w-0 truncate">
              <span className={cx('font-mono', step.failed ? 'text-danger' : 'text-fg-1')}>{step.action}</span>{' '}
              <span className="text-fg-2">{step.on}</span>
              {step.failed && <span className="sr-only"> (failed)</span>}
            </span>
          </li>
        ))}
      </ol>
    </Section>
  )
}

const REACHES: Record<ComputerView['network'], string> = {
  none: 'no network',
  gateway: 'network through Silt',
  full: 'public network',
  host: "this machine's network",
}

function details(view: ComputerView, agent: string | null | undefined, starting: boolean): [string, string][] {
  return [
    starting ? ['Desktop', `virtual · ${view.width || 1280}×${view.height || 800}`] : ['Runs', 'in a sandbox of its own'],
    ['Tools', profileName(profileOf(view.profile, agent))],
    ['Reaches', `${REACHES[view.network]} · checkout read-only`],
    ['Screenshots', view.sync_screenshots ? 'synced with the thread' : 'kept on this machine'],
  ]
}

/** The Computer tab's body, in each of the desktop's states. */
export function ComputerPanel({
  thread,
  view,
  entries,
  agent,
}: {
  thread: string
  view: ComputerView | undefined
  entries: HistoryEntry[]
  agent: string | null | undefined
}) {
  const control = useControl(thread)
  const driving = useHostDriving(thread)
  const name = agentName(agent ?? 'the agent')
  if (hosted() || !view) {
    return (
      <div className="flex flex-col gap-6 px-5 py-5">
        {hosted() ? (
          <p className="text-xs text-fg-2">The live view of the desktop is on the machine that runs the agent.</p>
        ) : (
          <span aria-busy="true" className="block aspect-[8/5] w-full animate-pulse rounded-md bg-surface-2" />
        )}
        <Actions entries={entries} />
      </div>
    )
  }
  if (view.state === 'running') {
    return (
      <div className="flex flex-col gap-6 px-5 py-5">
        <LiveView thread={thread} view={view} agent={name} />
        <Actions entries={entries} />
        <Section title="This desktop">
          <KeyValue rows={details(view, agent, false)} />
        </Section>
        <HostSection driving={driving} />
      </div>
    )
  }
  if (view.state === 'starting') {
    return (
      <div className="flex flex-col gap-6 px-5 py-5">
        <figure className="flex flex-col gap-1.5">
          <span aria-busy="true" className="block aspect-[8/5] w-full animate-pulse rounded-md bg-surface-2" />
          <figcaption className="text-2xs text-fg-3">
            <span className="text-fg-2">Virtual desktop · </span>1280×800 · starting
          </figcaption>
        </figure>
        <Section title="This desktop">
          <KeyValue rows={details(view, agent, false)} />
        </Section>
        <HostSection driving={driving} />
      </div>
    )
  }
  if (view.state === 'failed') {
    return (
      <div className="flex flex-col gap-6 px-5 py-5">
        <div role="alert" className="flex items-start gap-2 rounded-md bg-danger-tint px-3 py-2 text-sm text-fg-1">
          <Icon name="alert" className="mt-0.5 h-4 w-4 shrink-0 text-danger" />
          <span className="flex min-w-0 flex-col gap-1.5">
            <strong className="font-medium">The desktop couldn’t start</strong>
            <span className="text-xs text-fg-2">
              {name} gets the same answer from its next computer call. Fix what this says, then try again.
            </span>
          </span>
        </div>
        <pre className="max-h-64 overflow-y-auto rounded-sm border border-line bg-bg px-2.5 py-2 font-mono text-xs whitespace-pre-wrap text-fg-2">
          {view.error}
        </pre>
        <span className="flex flex-wrap items-center gap-1.5">
          <Button disabled={control.isPending} onClick={() => control.mutate('start')}>
            <Icon name="reload" className="h-3.5 w-3.5" />
            Try again
          </Button>
        </span>
        <Actions entries={entries} />
        <HostSection driving={driving} />
      </div>
    )
  }
  return (
    <div className="flex flex-col gap-6 px-5 py-5">
      <div className="flex justify-center rounded-md border border-line px-4 py-12">
        <span className="flex max-w-xs flex-col items-center gap-2 text-center text-xs text-fg-2">
          <Icon name="pointer" className="h-4 w-4" />
          <strong className="text-sm font-medium text-fg-1">No desktop yet</strong>
          {view.allowed ? (
            <>
              <span>
                {name} starts one the first time it uses the computer: a virtual desktop in a sandbox of its own. It never sees
                your screen.
              </span>
              <Button className="mt-1" disabled={control.isPending} onClick={() => control.mutate('start')}>
                Start it now
              </Button>
            </>
          ) : (
            <span>
              This thread doesn’t have computer use now; add it from the composer’s + menu, where its workspace’s rules allow it.
            </span>
          )}
        </span>
      </div>
      <Actions entries={entries} />
      <HostSection driving={driving} />
      {view.allowed && (
        <Section
          title="When it starts"
          aside={
            <Link to="/settings/$section" params={{ section: 'workspaces' }} className="text-accent-fg hover:text-fg-1">
              Workspace rules
            </Link>
          }
        >
          <KeyValue rows={details(view, agent, true)} />
        </Section>
      )}
    </div>
  )
}
