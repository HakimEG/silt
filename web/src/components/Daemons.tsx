// Settings › Daemons: the daemon that served this page, restarted on the
// build installed there, and in the desktop app the other machines it shows.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { type DaemonView, api } from '../api'
import { type AskedRestart, type DaemonState, agents, daemonState, pollEvery, stopsAtOnce, upFor } from '../daemons'
import { type Backend, switchBackend, useBackends } from '../desktop'
import { useNow } from '../now'
import { keys, message } from '../query'
import { SETTINGS_HEADING } from '../settingsContext'
import { agoWithSuffix } from '../time'
import { Banner, Button, Dot, Spinner, toast } from '../ui'
import { joined } from '../machines'
import { Row, Status } from './Machines'

const RESTART_HINT = 'their threads keep what they recorded'

function Code({ children, small = false }: { children: string; small?: boolean }) {
  return <code className={small ? 'font-mono text-xs' : 'font-mono'}>{children}</code>
}

/** Side by side, or one under another at full width on a phone. */
const CHOICES = 'flex flex-wrap items-center gap-2.5 max-md:flex-col max-md:items-stretch'

function HereStatus({ state, replaced }: { state: DaemonState; replaced: boolean }) {
  switch (state) {
    case 'restarting':
    case 'waiting':
      return (
        <span className="inline-flex items-center gap-1.5 text-xs text-fg-2">
          <Spinner />
          {state === 'restarting' ? 'restarting…' : 'restarts when idle'}
        </span>
      )
    case 'failed':
      return (
        <span className="inline-flex items-center gap-1.5 text-xs text-danger">
          <Dot tone="danger" />
          didn’t come back
        </span>
      )
    default:
      return (
        <span className="inline-flex items-center gap-1.5 text-xs">
          <Dot tone={replaced ? 'warn' : 'ok'} />
          {replaced ? 'old build' : 'running'}
        </span>
      )
  }
}

/** Waiting for its agents or ending their turns, when any work in it. */
function RestartChoice({
  view,
  busy,
  restart,
  cancel,
}: {
  view: DaemonView
  busy: boolean
  restart: (now: boolean) => void
  cancel?: () => void
}) {
  if (view.working === 0) {
    return (
      <div className={CHOICES}>
        <Button icon="reload" className="max-md:justify-center" onClick={() => restart(false)} disabled={busy}>
          Restart
        </Button>
      </div>
    )
  }
  return (
    <div className={CHOICES}>
      <Button icon="reload" className="max-md:justify-center" onClick={() => restart(false)} disabled={busy}>
        Restart once {view.working === 1 ? 'it finishes' : 'they finish'}
      </Button>
      <Button variant="danger" className="max-md:justify-center" onClick={() => restart(true)} disabled={busy}>
        Restart now
      </Button>
      {cancel && (
        <Button variant="ghost" className="max-md:justify-center" onClick={cancel} disabled={busy}>
          Cancel
        </Button>
      )}
      <span className="text-2xs text-fg-3">
        Restart now ends {agents(view.working)}’ turns; {RESTART_HINT}
      </span>
    </div>
  )
}

function Here({ shown, kind }: { shown?: Backend; kind: 'only' | 'shown' }) {
  const queries = useQueryClient()
  const [asked, setAsked] = useState<AskedRestart>()
  const [choosing, setChoosing] = useState(false)
  const [busy, setBusy] = useState(false)
  const now = useNow(asked ? 1000 : 30_000)
  const daemon = useQuery({
    queryKey: keys.daemon,
    queryFn: async () => {
      const fresh = await api.daemon()
      if (asked && fresh.started_ms !== asked.from) {
        setAsked(undefined)
        toast(`Restarted on silt ${fresh.version}`, 'ok')
      }
      return fresh
    },
    // Kept through the restart: a new start time is what says it came back.
    retry: false,
    refetchInterval: (query) => pollEvery(asked ? 'restarting' : 'running', query.state.data),
  })
  const view = daemon.data
  const state = daemonState(view, asked, now)
  const refresh = () => void queries.invalidateQueries({ queryKey: keys.daemon })

  if (!view) {
    return daemon.isError ? (
      <p className="px-4 py-3.5 text-xs text-danger">{message(daemon.error)}</p>
    ) : (
      <p className="px-4 py-3.5 text-sm text-fg-2">Looking…</p>
    )
  }

  const restart = (atOnce: boolean) => {
    setBusy(true)
    api.restartDaemon(atOnce).then(
      () => {
        if (stopsAtOnce(view, atOnce)) setAsked({ from: view.started_ms, at: Date.now() })
        setChoosing(false)
        setBusy(false)
        refresh()
      },
      (failure: unknown) => {
        setBusy(false)
        toast(message(failure), 'danger')
      },
    )
  }
  const cancel = () => {
    setBusy(true)
    api.cancelDaemonRestart().then(
      () => {
        setBusy(false)
        refresh()
      },
      (failure: unknown) => {
        setBusy(false)
        toast(message(failure), 'danger')
      },
    )
  }

  const running = state === 'running' || state === 'restarted'
  const build = view.replaced ? (
    <span key="build">
      runs <Code>{view.version}</Code>
      {view.installed && view.installed !== view.version && (
        <>
          {', '}
          <Code>{view.installed}</Code> is installed
        </>
      )}
    </span>
  ) : (
    <span key="build">
      silt <Code>{view.version}</Code>
    </span>
  )
  const meta =
    state === 'restarting'
      ? joined([
          kind === 'shown' && 'This window’s daemon',
          <span key="starting">starting {view.installed ? <Code>{view.installed}</Code> : 'the build installed'}</span>,
        ])
      : state === 'failed' && asked
        ? joined([kind === 'shown' && 'This window’s daemon', build, `stopped ${agoWithSuffix(asked.at, now)}`])
        : joined([
            kind === 'shown' && 'This window’s daemon',
            build,
            upFor(view.started_ms, now),
            view.working > 0 ? `${agents(view.working)} working` : 'no agents working',
          ])

  return (
    <Row
      name={shown?.label ?? 'This machine'}
      icon="laptop"
      tag={shown?.kind === 'wsl' ? 'WSL' : undefined}
      status={<HereStatus state={state} replaced={view.replaced} />}
      meta={meta}
      actions={
        running &&
        !view.replaced &&
        !choosing && (
          <Button size="sm" icon="reload" onClick={() => (view.working > 0 ? setChoosing(true) : restart(false))} disabled={busy}>
            Restart
          </Button>
        )
      }
    >
      {running && view.replaced && (
        <>
          <Banner tone="warn">
            <span className="font-medium">It still runs the build installed before.</span> Restart it to run the one installed
            since.
          </Banner>
          <RestartChoice view={view} busy={busy} restart={restart} />
        </>
      )}
      {running && !view.replaced && choosing && (
        <RestartChoice view={view} busy={busy} restart={restart} cancel={() => setChoosing(false)} />
      )}
      {state === 'waiting' && (
        <div className="flex flex-col gap-2.5 rounded-md bg-accent-tint px-4 py-3 text-sm" role="status">
          <span>
            <span className="font-medium">
              Restarts once {view.working === 1 ? 'its agent finishes its turn' : `its ${view.working} agents finish their turns`}
              .
            </span>{' '}
            New agents start once it’s back.
          </span>
          <div className={CHOICES}>
            <Button variant="danger" className="max-md:justify-center" onClick={() => restart(true)} disabled={busy}>
              Restart now
            </Button>
            <Button variant="ghost" className="max-md:justify-center" onClick={cancel} disabled={busy}>
              Don’t restart
            </Button>
            <span className="text-2xs text-fg-3">Restart now ends their turns; {RESTART_HINT}</span>
          </div>
        </div>
      )}
      {state === 'restarting' && (
        <div className="flex items-center gap-2 text-sm text-fg-2" role="status">
          <Spinner />
          The daemon is restarting; this page picks up where it was once it’s back.
        </div>
      )}
      {state === 'failed' && asked && (
        <>
          <Banner tone="danger" urgent>
            It stopped, but no daemon answered since. Start it with <Code small>silt daemon start</Code> on that machine; its log
            says why it didn’t: <Code small>{view.log}</Code>
          </Banner>
          <div className="flex flex-wrap gap-2">
            <Button size="sm" onClick={() => void daemon.refetch()}>
              Check again
            </Button>
          </div>
        </>
      )}
    </Row>
  )
}

/** Another machine the desktop app shows, whose daemon restarts from its own page. */
function Elsewhere({ backend }: { backend: Backend }) {
  return (
    <Row
      name={backend.label}
      icon={backend.kind === 'ssh' ? 'terminal' : 'laptop'}
      destination={backend.kind === 'ssh' ? backend.destination : undefined}
      tag={backend.kind === 'wsl' ? 'WSL' : undefined}
      status={<Status backend={backend} shown={false} />}
      meta={joined([
        backend.version && `silt ${backend.version}`,
        backend.pendingRestart ? `restarts once ${agents(backend.pendingRestart)} finish` : null,
        'open it to restart its daemon',
      ])}
      actions={
        backend.state !== 'failed' && (
          <Button size="sm" onClick={() => switchBackend(backend.id)}>
            Open
          </Button>
        )
      }
    />
  )
}

export function DaemonsSettings() {
  const { backends, current } = useBackends()
  const shown = backends.find((backend) => backend.id === current)
  const others = backends.filter((backend) => backend.id !== current)
  return (
    <section aria-label="Daemons" className="flex flex-col gap-3.5">
      <div className="flex min-h-7 items-center gap-2.5">
        <h2 className={SETTINGS_HEADING}>Daemons</h2>
      </div>
      <p className="text-sm text-fg-2">
        Each machine runs a daemon. It records your agents’ sessions, runs the agents you start in Silt, and syncs. Restarting one
        puts it on the build installed there; threads keep everything they recorded.
      </p>
      <div className="rounded-md border border-line bg-elevated">
        <Here shown={shown} kind={others.length > 0 ? 'shown' : 'only'} />
        {others.map((backend) => (
          <Elsewhere key={backend.id} backend={backend} />
        ))}
      </div>
      <p className="text-xs text-fg-2">
        From a terminal on that machine: <Code>silt daemon restart</Code>, which also waits for its agents to finish.
      </p>
    </section>
  )
}
