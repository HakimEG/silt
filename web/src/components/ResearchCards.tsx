import { useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { useState } from 'react'
import { api, type Effort, type ResearchRunView, type SourceScope, type SubQuestion, type WorkerView } from '../api'
import { keys, message } from '../query'
import { effortLabel, isResearchActive, scopeLabel, stageLabel } from '../research'
import { Button, Dot, Icon, Input, Spinner, cx, toast } from '../ui'

const STAGES = [
  { id: 'plan', label: 'Plan' },
  { id: 'investigate', label: 'Investigate' },
  { id: 'synthesize', label: 'Synthesize' },
  { id: 'verify', label: 'Verify' },
] as const

function stageIndex(stage: ResearchRunView['stage']): number {
  switch (stage) {
    case 'scoping':
    case 'awaiting_plan':
      return 0
    case 'investigating':
      return 1
    case 'synthesizing':
      return 2
    case 'verifying':
      return 3
    case 'done':
      return 4
    default:
      return 1
  }
}

function isolationBadge(isolation: WorkerView['isolation']): {
  label: string
  icon: 'shieldCheck' | 'shieldAlert' | 'lock'
  tone: string
} {
  switch (isolation) {
    case 'web_sandboxed':
      return { label: 'Web · sandboxed', icon: 'shieldCheck', tone: 'text-ok' }
    case 'web_unsandboxed':
      return { label: 'Web · unsandboxed', icon: 'shieldAlert', tone: 'text-warn' }
    case 'local_offline':
      return { label: 'Local · offline', icon: 'lock', tone: 'text-fg-2' }
  }
}

function workerDotTone(state: WorkerView['state']): 'ok' | 'accent' | 'danger' | 'idle' {
  switch (state) {
    case 'done':
      return 'ok'
    case 'running':
      return 'accent'
    case 'failed':
      return 'danger'
    default:
      return 'idle'
  }
}

function formatDuration(startMs: number, endMs?: number | null): string {
  const elapsed = Math.max(0, (endMs ?? Date.now()) - startMs)
  const secs = Math.floor(elapsed / 1000)
  if (secs < 60) return `${secs}s`
  const mins = Math.floor(secs / 60)
  const rem = secs % 60
  return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`
}

/** Compact pinned strip above the thread composer while a deep research run is active. */
export function ResearchStrip({
  runs,
  onOpenArtifact,
}: {
  runs: ResearchRunView[]
  onOpenArtifact?: (id: string, version?: number | null) => void
}) {
  const queries = useQueryClient()
  const active = runs.filter((r) => isResearchActive(r.stage) || r.stage === 'awaiting_plan')
  if (active.length === 0) return null
  return (
    <div data-testid="running-research" aria-label="Active deep research" className="flex flex-col gap-1.5">
      {active.map((run) => {
        const doneWorkers = run.workers.filter((w) => w.state === 'done').length
        return (
          <div
            key={run.id}
            className={cx(
              'flex flex-wrap items-center gap-2 rounded-md border px-3 py-1.5 text-xs',
              run.stage === 'awaiting_plan' ? 'border-accent/50 bg-accent-tint text-fg-1' : 'border-line bg-surface-1 text-fg-2',
            )}
          >
            {isResearchActive(run.stage) ? (
              <Spinner className="h-3.5 w-3.5 text-accent-fg" />
            ) : (
              <Icon name="compass" className="h-3.5 w-3.5 text-accent-fg" />
            )}
            <span className="min-w-0 flex-1 truncate font-medium text-fg-1">
              {stageLabel(run.stage)} · {run.title}
            </span>
            {run.workers.length > 0 && (
              <span className="font-mono text-2xs text-fg-2">
                {doneWorkers}/{run.workers.length} workers · {run.sources.length} sources
              </span>
            )}
            {run.report_artifact_id && onOpenArtifact && (
              <Button size="sm" variant="ghost" onClick={() => onOpenArtifact(run.report_artifact_id!, run.report_version)}>
                Open report
              </Button>
            )}
            {run.stage === 'investigating' && (
              <Button
                size="sm"
                variant="ghost"
                onClick={() =>
                  void api
                    .researchSynthesize(run.id)
                    .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                    .catch((e: unknown) => toast(message(e), 'danger'))
                }
              >
                Synthesize now
              </Button>
            )}
            <Button
              size="sm"
              variant="ghost"
              onClick={() =>
                void api
                  .researchStop(run.id)
                  .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                  .catch((e: unknown) => toast(message(e), 'danger'))
              }
            >
              Stop
            </Button>
          </div>
        )
      })}
    </div>
  )
}

/** Inline conversation card for one Deep Research run across all lifecycle states. */
export function ResearchRunCard({
  run,
  onOpenArtifact,
}: {
  run: ResearchRunView
  onOpenArtifact?: (id: string, version?: number | null) => void
}) {
  if (run.stage === 'scoping') {
    return <ScopingCard run={run} />
  }
  if (run.stage === 'awaiting_plan') {
    return <PlanApprovalCard run={run} onOpenArtifact={onOpenArtifact} />
  }
  return <ProgressAndSummaryCard run={run} onOpenArtifact={onOpenArtifact} />
}

function ScopingCard({ run }: { run: ResearchRunView }) {
  const queries = useQueryClient()
  const [stopping, setStopping] = useState(false)
  return (
    <section
      data-testid="research-scoping-card"
      aria-label="Drafting research plan"
      className="flex flex-col gap-3 rounded-md border border-line bg-elevated p-4"
    >
      <div className="flex items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-2">
          <Spinner className="h-4 w-4 shrink-0 text-accent-fg" />
          <div className="min-w-0">
            <h3 className="truncate text-sm font-medium text-fg-1">Drafting research plan…</h3>
            <p className="truncate text-xs text-fg-2">
              {run.lead_agent_name} · {effortLabel(run.effort)} · {run.sources_enabled.map(scopeLabel).join(', ')}
            </p>
          </div>
        </div>
        <Button
          size="sm"
          variant="ghost"
          disabled={stopping}
          onClick={() => {
            setStopping(true)
            void api
              .researchStop(run.id)
              .then(() => queries.invalidateQueries({ queryKey: keys.research }))
              .catch((e: unknown) => toast(message(e), 'danger'))
              .finally(() => setStopping(false))
          }}
        >
          Cancel
        </Button>
      </div>
      <div className="flex flex-col gap-2">
        <div className="h-3 w-4/5 animate-pulse rounded-sm bg-surface-2" />
        <div className="h-3 w-3/5 animate-pulse rounded-sm bg-surface-2" />
      </div>
    </section>
  )
}

function PlanApprovalCard({
  run,
  onOpenArtifact,
}: {
  run: ResearchRunView
  onOpenArtifact?: (id: string, version?: number | null) => void
}) {
  const queries = useQueryClient()
  const [questions, setQuestions] = useState<SubQuestion[]>(() => run.plan?.sub_questions ?? [])
  const [effort, setEffort] = useState<Effort>(run.effort)
  const [maxParallel, setMaxParallel] = useState<number>(run.max_parallel || 4)
  const [newQ, setNewQ] = useState('')
  const [reviseNote, setReviseNote] = useState('')
  const [busy, setBusy] = useState(false)
  const [unisolated, setUnisolated] = useState(false)
  // Without a sandbox here, web workers run only if the person allows them outside it (ADR 0164).
  const noSandbox = run.sandbox_blocked || (!run.sandbox_available && run.sources_enabled.includes('web'))

  const approve = (localOnlyFallback = false) => {
    setBusy(true)
    api
      .researchApprove(run.id, {
        effort,
        max_parallel: maxParallel,
        sub_questions: questions,
        local_only_fallback: localOnlyFallback,
        allow_unisolated_web: unisolated && !localOnlyFallback,
      })
      .then(() => queries.invalidateQueries({ queryKey: keys.research }))
      .catch((e: unknown) => toast(message(e), 'danger'))
      .finally(() => setBusy(false))
  }

  const revise = () => {
    if (!reviseNote.trim()) return
    setBusy(true)
    api
      .researchRevise(run.id, reviseNote.trim())
      .then(() => {
        setReviseNote('')
        return queries.invalidateQueries({ queryKey: keys.research })
      })
      .catch((e: unknown) => toast(message(e), 'danger'))
      .finally(() => setBusy(false))
  }

  const addQuestion = () => {
    const trimmed = newQ.trim()
    if (!trimmed) return
    const nextId = `q${questions.length + 1}`
    setQuestions([
      ...questions,
      {
        id: nextId,
        question: trimmed,
        sources: run.sources_enabled as SourceScope[],
        counter_check: false,
        enabled: true,
        isolation: run.offline ? 'local_offline' : 'web_sandboxed',
      },
    ])
    setNewQ('')
  }

  const enabledCount = questions.filter((q) => q.enabled && q.question.trim()).length

  return (
    <section
      data-testid="research-plan-card"
      aria-label="Research plan to approve"
      className="flex flex-col gap-3.5 rounded-md border border-accent/60 bg-elevated p-4 shadow-xs"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="flex items-start gap-2">
          <Icon name="compass" className="mt-0.5 h-4 w-4 shrink-0 text-accent-fg" />
          <div>
            <h3 className="text-sm font-medium text-fg-1">Research plan to approve</h3>
            <p className="text-xs text-fg-2">{run.plan?.refined_question || run.question}</p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-2xs">
          <span className="rounded-sm bg-surface-1 px-2 py-0.5 font-mono text-fg-2">Lead: {run.lead_agent_name}</span>
          <span className="rounded-sm bg-surface-1 px-2 py-0.5 font-mono text-fg-2">Workers: {run.worker_agent_name}</span>
          {run.verifier_agent_name && (
            <span className="rounded-sm bg-surface-1 px-2 py-0.5 font-mono text-fg-2">Verifier: {run.verifier_agent_name}</span>
          )}
        </div>
      </div>

      {run.plan?.notes && <p className="text-xs text-fg-2">{run.plan.notes}</p>}

      {run.plan && (run.plan.related_reports ?? []).length > 0 && (
        <div className="flex flex-col gap-1 rounded-sm border border-line-subtle bg-surface-1 px-3 py-2 text-xs">
          <span className="font-mono text-2xs tracking-[0.06em] text-fg-2 uppercase">Related past reports in this workspace</span>
          {(run.plan.related_reports ?? []).map((rel) => (
            <div key={rel.artifact_id} className="flex items-center justify-between gap-2">
              <span className="truncate text-fg-1">{rel.title}</span>
              <span className="flex shrink-0 items-center gap-2 font-mono text-2xs text-fg-3">
                <span>
                  {rel.verified_claims}/{rel.total_claims} verified
                </span>
                {rel.thread === run.thread && onOpenArtifact ? (
                  <button
                    type="button"
                    className="text-accent-fg hover:underline"
                    onClick={() => onOpenArtifact(rel.artifact_id, null)}
                  >
                    Open
                  </button>
                ) : (
                  <Link to="/t/$id" params={{ id: rel.thread }} className="text-accent-fg hover:underline">
                    View thread
                  </Link>
                )}
              </span>
            </div>
          ))}
        </div>
      )}

      {noSandbox && (
        <div
          role="alert"
          data-testid="research-sandbox-blocked"
          className="flex flex-col gap-2 rounded-sm border border-warn/50 bg-warn/10 p-3 text-xs text-fg-1"
        >
          <div className="flex items-start gap-2">
            <Icon name="shieldAlert" className="mt-0.5 h-4 w-4 shrink-0 text-warn" />
            <div>
              <p className="font-medium">No sandbox for public web workers</p>
              <p className="mt-0.5 text-fg-2">
                {run.error ||
                  "Public web workers need Silt's sandbox, which isn't available on this machine. Run `silt access doctor` or continue with local sources only."}
              </p>
            </div>
          </div>
          {!run.sandbox_required && (
            <label className="flex items-start gap-2 text-fg-1">
              <input
                type="checkbox"
                aria-label="Run this research outside the sandbox"
                checked={unisolated}
                onChange={(event) => setUnisolated(event.target.checked)}
                className="mt-0.5 accent-[var(--color-warn)]"
              />
              <span>
                Run this research outside the sandbox
                <span className="block text-fg-2">
                  Its web workers, writer and critic would run as you, able to read your files, while they read untrusted pages.
                </span>
              </span>
            </label>
          )}
          <div className="flex flex-wrap gap-2">
            <Button size="sm" variant="primary" disabled={busy} onClick={() => approve(true)}>
              Run with repo & attachments only
            </Button>
            {unisolated && (
              <Button size="sm" variant="ghost" disabled={busy || enabledCount === 0} onClick={() => approve(false)}>
                Run outside the sandbox
              </Button>
            )}
          </div>
        </div>
      )}

      <div className="flex flex-col gap-2">
        <span className="font-mono text-2xs tracking-[0.08em] text-fg-2 uppercase">Sub-questions ({enabledCount} active)</span>
        <ul className="flex flex-col gap-1.5">
          {questions.map((sq, idx) => (
            <li
              key={sq.id}
              className={cx(
                'flex items-start gap-2 rounded-sm border border-line-subtle bg-surface-1 px-2.5 py-2 text-sm',
                !sq.enabled && 'opacity-55',
              )}
            >
              <input
                type="checkbox"
                aria-label={`Include sub-question ${idx + 1}`}
                checked={sq.enabled}
                onChange={(event) =>
                  setQuestions(questions.map((item, i) => (i === idx ? { ...item, enabled: event.target.checked } : item)))
                }
                className="mt-1 h-4 w-4 accent-[var(--accent)]"
              />
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                <input
                  type="text"
                  aria-label={`Sub-question ${idx + 1} text`}
                  value={sq.question}
                  onChange={(event) =>
                    setQuestions(questions.map((item, i) => (i === idx ? { ...item, question: event.target.value } : item)))
                  }
                  className="w-full bg-transparent text-sm text-fg-1 focus:outline-none"
                />
                <div className="flex flex-wrap items-center gap-1.5 text-2xs text-fg-2">
                  {sq.sources.map((scope) => (
                    <span key={scope} className="rounded-sm bg-elevated px-1.5 py-0.5 font-mono">
                      {scopeLabel(scope)}
                    </span>
                  ))}
                  {sq.counter_check && (
                    <span className="rounded-sm bg-warn/15 px-1.5 py-0.5 font-mono text-warn-fg">Counter-evidence</span>
                  )}
                </div>
              </div>
              <button
                type="button"
                aria-label={`Remove sub-question ${idx + 1}`}
                onClick={() => setQuestions(questions.filter((_, i) => i !== idx))}
                className="rounded-sm p-1 text-fg-3 hover:bg-surface-2 hover:text-fg-1"
              >
                <Icon name="x" className="h-3.5 w-3.5" />
              </button>
            </li>
          ))}
        </ul>

        <div className="flex gap-1.5">
          <Input
            aria-label="Add a sub-question"
            placeholder="Add another angle or sub-question…"
            value={newQ}
            onChange={(event) => setNewQ(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') {
                event.preventDefault()
                addQuestion()
              }
            }}
            className="min-w-0 flex-1 text-xs"
          />
          <Button size="sm" variant="ghost" disabled={!newQ.trim()} onClick={addQuestion}>
            <Icon name="plus" className="h-3.5 w-3.5" />
            Add
          </Button>
        </div>
      </div>

      <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line-subtle pt-3">
        <div className="flex flex-wrap items-center gap-3 text-xs">
          <label className="flex items-center gap-1.5 text-fg-2">
            <span>Effort</span>
            <select
              aria-label="Plan effort"
              value={effort}
              onChange={(event) => setEffort(event.target.value as Effort)}
              className="rounded-sm border border-line bg-surface-1 px-2 py-1 text-xs text-fg-1"
            >
              <option value="quick">Quick</option>
              <option value="standard">Standard</option>
              <option value="thorough">Thorough</option>
            </select>
          </label>
          <label className="flex items-center gap-1.5 text-fg-2">
            <span>Parallel workers</span>
            <select
              aria-label="Parallel workers"
              value={maxParallel}
              onChange={(event) => setMaxParallel(Number(event.target.value))}
              className="rounded-sm border border-line bg-surface-1 px-2 py-1 text-xs text-fg-1"
            >
              {[1, 2, 3, 4, 6].map((n) => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
          </label>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="ghost"
            disabled={busy}
            onClick={() => {
              setBusy(true)
              void api
                .researchStop(run.id)
                .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                .catch((e: unknown) => toast(message(e), 'danger'))
                .finally(() => setBusy(false))
            }}
          >
            Cancel
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={busy || enabledCount === 0 || (noSandbox && !unisolated)}
            onClick={() => approve(false)}
          >
            Start research
          </Button>
        </div>
      </div>

      <div className="flex items-center gap-1.5 border-t border-line-subtle pt-2.5">
        <Input
          aria-label="Ask to revise plan"
          placeholder="Or ask the planner to revise this plan (e.g. focus more on latency benchmarks)…"
          value={reviseNote}
          onChange={(event) => setReviseNote(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && reviseNote.trim()) {
              event.preventDefault()
              revise()
            }
          }}
          className="min-w-0 flex-1 text-xs"
        />
        <Button size="sm" variant="ghost" disabled={busy || !reviseNote.trim()} onClick={revise}>
          Revise plan
        </Button>
      </div>
    </section>
  )
}

function ProgressAndSummaryCard({
  run,
  onOpenArtifact,
}: {
  run: ResearchRunView
  onOpenArtifact?: (id: string, version?: number | null) => void
}) {
  const queries = useQueryClient()
  const [expandedWorker, setExpandedWorker] = useState<string | null>(null)
  const [showSources, setShowSources] = useState(false)
  const [steerNote, setSteerNote] = useState('')
  const [busy, setBusy] = useState(false)

  const currentStep = stageIndex(run.stage)
  const active = isResearchActive(run.stage)
  const failedWorkers = run.workers.filter((w) => w.state === 'failed')
  const doneWorkers = run.workers.filter((w) => w.state === 'done')
  const blockedSources = run.sources.filter((s) => s.status === 'blocked' || s.status === 'paywalled' || s.status === 'broken')

  const sendSteer = () => {
    if (!steerNote.trim()) return
    setBusy(true)
    api
      .researchSteer(run.id, steerNote.trim())
      .then(() => {
        setSteerNote('')
        toast('Steering note sent to workers', 'ok')
        return queries.invalidateQueries({ queryKey: keys.research })
      })
      .catch((e: unknown) => toast(message(e), 'danger'))
      .finally(() => setBusy(false))
  }

  return (
    <section
      data-testid="research-progress-card"
      aria-label={`Deep research: ${run.title}`}
      className="flex flex-col gap-3 rounded-md border border-line bg-elevated p-4"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="flex min-w-0 items-start gap-2">
          {active ? (
            <Spinner className="mt-0.5 h-4 w-4 shrink-0 text-accent-fg" />
          ) : (
            <Icon
              name={run.stage === 'done' ? 'compass' : run.stage === 'failed' ? 'alert' : 'stop'}
              className={cx(
                'mt-0.5 h-4 w-4 shrink-0',
                run.stage === 'done' ? 'text-accent-fg' : run.stage === 'failed' ? 'text-danger' : 'text-fg-2',
              )}
            />
          )}
          <div className="min-w-0">
            <h3 className="text-sm font-medium text-fg-1">{run.title}</h3>
            <p className="font-mono text-2xs text-fg-2">
              {stageLabel(run.stage)} · {effortLabel(run.effort)} · {formatDuration(run.started_ms, run.ended_ms)} ·{' '}
              {run.sources.length} sources
              {blockedSources.length > 0 ? ` (${blockedSources.length} gated/broken)` : ''}
            </p>
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {run.verification && run.verification.total_claims > 0 && (
            <span
              className={cx(
                'inline-flex items-center gap-1 rounded-sm px-2 py-0.5 font-mono text-2xs',
                run.verification.broken > 0
                  ? 'bg-danger/15 text-danger'
                  : run.verification.partial > 0
                    ? 'bg-warn/15 text-warn-fg'
                    : 'bg-ok/15 text-ok',
              )}
            >
              <Icon name="check" className="h-3 w-3" />
              {run.verification.verified}/{run.verification.total_claims} verified
            </span>
          )}
          {run.report_artifact_id && onOpenArtifact && (
            <Button size="sm" variant="primary" onClick={() => onOpenArtifact(run.report_artifact_id!, run.report_version)}>
              Open report
            </Button>
          )}
          {run.stage === 'investigating' && (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy || doneWorkers.length === 0}
              onClick={() => {
                setBusy(true)
                void api
                  .researchSynthesize(run.id)
                  .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                  .catch((e: unknown) => toast(message(e), 'danger'))
                  .finally(() => setBusy(false))
              }}
            >
              Synthesize now
            </Button>
          )}
          {active && (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              onClick={() => {
                setBusy(true)
                void api
                  .researchStop(run.id)
                  .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                  .catch((e: unknown) => toast(message(e), 'danger'))
                  .finally(() => setBusy(false))
              }}
            >
              Stop
            </Button>
          )}
        </div>
      </div>

      {/* 4-stage pipeline indicator */}
      <div className="grid grid-cols-4 gap-1.5" role="list" aria-label="Research stages">
        {STAGES.map((step, idx) => {
          const completed = currentStep > idx
          const current = currentStep === idx && active
          return (
            <div
              key={step.id}
              role="listitem"
              className={cx(
                'flex items-center gap-1.5 rounded-sm border px-2 py-1 text-2xs',
                completed
                  ? 'border-ok/30 bg-ok/10 text-fg-1'
                  : current
                    ? 'border-accent/50 bg-accent-tint font-medium text-accent-fg'
                    : 'border-line-subtle bg-surface-1 text-fg-3',
              )}
            >
              {completed ? (
                <Icon name="check" className="h-3 w-3 shrink-0 text-ok" />
              ) : current ? (
                <Spinner className="h-3 w-3 shrink-0" />
              ) : (
                <span className="h-1.5 w-1.5 rounded-full bg-fg-3/40" />
              )}
              <span className="truncate">{step.label}</span>
            </div>
          )
        })}
      </div>

      {run.error && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 rounded-sm border border-warn/40 bg-warn/10 px-3 py-2 text-xs text-fg-1"
        >
          <span className="flex items-start gap-2">
            <Icon name="alert" className="mt-0.5 h-3.5 w-3.5 shrink-0 text-warn" />
            <span>{run.error}</span>
          </span>
          {failedWorkers.length > 0 && doneWorkers.length > 0 && run.stage === 'investigating' && (
            <Button
              size="sm"
              variant="primary"
              disabled={busy}
              onClick={() => {
                setBusy(true)
                void api
                  .researchSynthesize(run.id)
                  .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                  .catch((e: unknown) => toast(message(e), 'danger'))
                  .finally(() => setBusy(false))
              }}
            >
              Synthesize with {doneWorkers.length} completed
            </Button>
          )}
        </div>
      )}

      {/* Parallel worker list */}
      {run.workers.length > 0 && (
        <ul className="flex flex-col gap-1.5">
          {run.workers.map((worker) => {
            const iso = isolationBadge(worker.isolation)
            const open = expandedWorker === worker.id
            return (
              <li key={worker.id} className="overflow-hidden rounded-sm border border-line-subtle bg-surface-1">
                <div className="flex flex-wrap items-center gap-2 px-2.5 py-2 text-xs">
                  <Dot tone={workerDotTone(worker.state)} />
                  <button
                    type="button"
                    onClick={() => setExpandedWorker(open ? null : worker.id)}
                    className="flex min-w-0 flex-1 items-center gap-1.5 text-left text-fg-1 hover:text-accent-fg"
                  >
                    <span className="truncate font-medium">{worker.question}</span>
                    {worker.counter_check && (
                      <span className="shrink-0 rounded-sm bg-warn/15 px-1 py-0.5 font-mono text-2xs text-warn-fg">Counter</span>
                    )}
                  </button>
                  <span className={cx('inline-flex shrink-0 items-center gap-1 font-mono text-2xs', iso.tone)}>
                    <Icon name={iso.icon} className="h-3 w-3" />
                    {iso.label}
                  </span>
                  <span className="shrink-0 font-mono text-2xs text-fg-3">
                    {worker.agent_name} · {worker.sources_count} src
                  </span>
                  {worker.thread && (
                    <Link to="/t/$id" params={{ id: worker.thread }} className="shrink-0 text-2xs text-accent-fg hover:underline">
                      Inspect
                    </Link>
                  )}
                  {(worker.state === 'failed' || worker.state === 'stopped') && run.stage !== 'done' && (
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={busy}
                      onClick={() => {
                        setBusy(true)
                        void api
                          .researchRetryWorker(run.id, worker.id)
                          .then(() => queries.invalidateQueries({ queryKey: keys.research }))
                          .catch((e: unknown) => toast(message(e), 'danger'))
                          .finally(() => setBusy(false))
                      }}
                    >
                      Retry
                    </Button>
                  )}
                </div>
                {worker.why && worker.state === 'failed' && (
                  <p className="border-t border-line-subtle px-3 py-1.5 text-2xs text-danger">{worker.why}</p>
                )}
                {open && worker.brief && (
                  <pre className="max-h-56 overflow-auto border-t border-line-subtle bg-elevated px-3 py-2 font-sans text-xs leading-relaxed whitespace-pre-wrap text-fg-2">
                    {worker.brief}
                  </pre>
                )}
              </li>
            )
          })}
        </ul>
      )}

      {/* Steering input while investigating */}
      {run.stage === 'investigating' && (
        <div className="flex items-center gap-1.5">
          <Input
            aria-label="Steer investigation"
            placeholder="Steer active workers (e.g. prioritize 2026 benchmarks, skip marketing posts)…"
            value={steerNote}
            onChange={(event) => setSteerNote(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && steerNote.trim()) {
                event.preventDefault()
                sendSteer()
              }
            }}
            className="min-w-0 flex-1 text-xs"
          />
          <Button size="sm" variant="ghost" disabled={busy || !steerNote.trim()} onClick={sendSteer}>
            Steer
          </Button>
        </div>
      )}

      {/* Collapsible Source Ledger */}
      {run.sources.length > 0 && (
        <div className="border-t border-line-subtle pt-2">
          <button
            type="button"
            onClick={() => setShowSources((was) => !was)}
            className="inline-flex items-center gap-1.5 text-xs font-medium text-fg-2 hover:text-fg-1"
          >
            <Icon name="chevronDown" className={cx('h-3.5 w-3.5 transition-transform', !showSources && '-rotate-90')} />
            Source ledger ({run.sources.length})
          </button>
          {showSources && (
            <ul className="mt-2 flex max-h-60 flex-col gap-1 overflow-auto text-xs">
              {run.sources.map((src) => (
                <li key={src.id} className="flex flex-wrap items-center gap-2 rounded-sm bg-surface-1 px-2.5 py-1.5">
                  <span className="font-mono text-2xs text-fg-3">{src.id}</span>
                  <span className="font-medium text-fg-1">{src.domain}</span>
                  <span className="min-w-0 flex-1 truncate text-fg-2">{src.title || src.url}</span>
                  <span
                    className={cx(
                      'rounded-sm px-1.5 py-0.5 font-mono text-2xs',
                      src.status === 'ok'
                        ? 'bg-ok/15 text-ok'
                        : src.status === 'broken'
                          ? 'bg-danger/15 text-danger'
                          : 'bg-warn/15 text-warn-fg',
                    )}
                  >
                    {src.status}
                    {src.http_status ? ` ${src.http_status}` : ''}
                  </span>
                  {src.url.startsWith('http') && (
                    <a
                      href={src.url}
                      target="_blank"
                      rel="noreferrer"
                      className="text-fg-3 hover:text-accent-fg"
                      aria-label={`Open ${src.domain}`}
                    >
                      <Icon name="external" className="h-3.5 w-3.5" />
                    </a>
                  )}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </section>
  )
}
