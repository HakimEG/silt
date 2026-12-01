import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { type AgentUsage, api } from '../api'
import { useNow } from '../now'
import { keys, message } from '../query'
import { agentKey } from '../rules'
import { hosted } from '../served'
import { agoWithSuffix, resetsAt } from '../time'
import { Icon, Popover, cx } from '../ui'
import { GHOST_CHIP } from './ChipSelect'

/** Agents whose plan usage Silt reads, by `agentKey`; others aren't asked. */
const READ = ['claude', 'codex', 'copilot', 'agy']

/** How full a limit is, as a colour: ok, then a warning from 75 %, then danger from 90 %. */
function tone(percent: number): string {
  return percent >= 90 ? 'text-danger' : percent >= 75 ? 'text-warn-fg' : 'text-ok'
}

function Ring({ percent }: { percent: number }) {
  const radius = 6
  const around = 2 * Math.PI * radius
  return (
    <svg viewBox="0 0 16 16" className="h-4 w-4 -rotate-90" aria-hidden="true">
      <circle cx="8" cy="8" r={radius} fill="none" strokeWidth="2" className="stroke-line" />
      <circle
        cx="8"
        cy="8"
        r={radius}
        fill="none"
        strokeWidth="2"
        stroke="currentColor"
        strokeLinecap="round"
        strokeDasharray={around}
        strokeDashoffset={around * (1 - Math.min(100, Math.max(0, percent)) / 100)}
        className={tone(percent)}
      />
    </svg>
  )
}

export function UsagePanel({
  usage,
  now,
  onRefresh,
  refreshing = false,
  refreshError = null,
}: {
  usage: AgentUsage
  now: number
  onRefresh?: () => void
  refreshing?: boolean
  refreshError?: string | null
}) {
  const title = `Plan usage limits${usage.plan ? ` · ${usage.plan}` : ''}`
  const refreshTitle =
    usage.read_ms > 0 ? `Refresh plan usage · updated ${agoWithSuffix(usage.read_ms, now)}` : 'Refresh plan usage'
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="min-w-0 truncate text-fg-2" title={title}>
          {title}
        </span>
        <span className="flex shrink-0 items-center gap-1.5">
          {onRefresh && (
            <button
              type="button"
              aria-label="Refresh plan usage"
              title={refreshTitle}
              disabled={refreshing}
              aria-busy={refreshing || undefined}
              onClick={onRefresh}
              className="-my-1 inline-flex items-center justify-center rounded-sm p-1 text-fg-2 hover:bg-surface-2 hover:text-fg-1 disabled:cursor-default disabled:hover:bg-transparent disabled:hover:text-fg-2 max-md:-mx-1.5 max-md:-my-2.5 max-md:min-h-11 max-md:min-w-11"
            >
              <Icon name="reload" className={cx('h-3.5 w-3.5', refreshing && 'animate-spin motion-reduce:animate-none')} />
            </button>
          )}
          <a href={usage.page} target="_blank" rel="noreferrer" className="shrink-0 text-fg-1 hover:underline">
            See all →
          </a>
        </span>
      </div>
      {usage.limits.map((limit) => {
        const percent = Math.round(limit.used_percent)
        return (
          <div key={limit.name} className="flex flex-col gap-1.5">
            <div className="flex items-baseline justify-between gap-4 text-xs">
              <span className="text-fg-1">{limit.name}</span>
              <span className="shrink-0 text-fg-2 tabular-nums">
                {limit.resets_at_ms !== null && `${resetsAt(limit.resets_at_ms, now)} · `}
                {percent}%
              </span>
            </div>
            <div
              role="meter"
              aria-label={limit.name}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={percent}
              className="h-1 overflow-hidden rounded-full bg-surface-3"
            >
              <div
                className={cx('h-full rounded-full bg-current', tone(limit.used_percent))}
                style={{ width: `${Math.min(100, limit.used_percent)}%` }}
              />
            </div>
          </div>
        )
      })}
      {usage.recorded && <p className="text-2xs text-fg-3">As {usage.agent} last recorded it; asking again failed.</p>}
      {refreshError && (
        <p role="alert" className="text-2xs text-danger">
          {refreshError}
        </p>
      )}
    </div>
  )
}

/**
 * How much of its plan the agent has used, as a ring in the composer's row that fills with the fullest limit;
 * opened, each limit with when it resets (ADR 0095). Nothing shows where the agent has no plan limits to read.
 */
export function UsageRing({ agent, thread }: { agent: string; thread?: string }) {
  const now = useNow()
  const queries = useQueryClient()
  const usage = useQuery({
    queryKey: keys.usage(agent, thread),
    queryFn: () => api.usage(agent, thread),
    enabled: READ.includes(agentKey(agent)) && !hosted(),
    // The daemon keeps an answer a minute, so this asks the provider at most that often.
    refetchInterval: (query) => (query.state.data ? 60_000 : false),
  })
  const refresh = useMutation({
    mutationFn: async (target: { agent: string; thread?: string }) => {
      const fresh = await api.usage(target.agent, target.thread, { refresh: true })
      if (fresh.limits.length === 0) throw new Error(fresh.unavailable ?? "Couldn't refresh plan usage.")
      return fresh
    },
    onSuccess: (fresh, target) => {
      queries.setQueryData(keys.usage(target.agent, target.thread), fresh)
    },
  })
  const data = usage.data
  if (!data || data.limits.length === 0) return null
  const fullest = Math.max(...data.limits.map((limit) => limit.used_percent))
  const sameTarget = refresh.variables?.agent === agent && refresh.variables?.thread === thread
  const refreshError = sameTarget && refresh.isError && usage.dataUpdatedAt <= refresh.submittedAt ? message(refresh.error) : null
  return (
    <Popover
      label="plan usage"
      triggerLabel={`plan usage: ${Math.round(fullest)}% of the fullest limit used`}
      triggerClassName={cx(GHOST_CHIP, 'aria-expanded:bg-surface-2')}
      panelClassName="w-80 max-md:w-[calc(100vw-16px)] p-3"
      align="right"
      trigger={
        <span className="inline-flex items-center" title={`${data.agent}'s plan usage`}>
          <Ring percent={fullest} />
        </span>
      }
    >
      <UsagePanel
        usage={data}
        now={now}
        onRefresh={() => refresh.mutate({ agent, thread })}
        refreshing={sameTarget && refresh.isPending}
        refreshError={refreshError}
      />
    </Popover>
  )
}
