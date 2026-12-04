import { Link } from '@tanstack/react-router'
import { useEffect, useRef, useState } from 'react'
import type { Effort, SourceScope, WorkspaceView } from '../api'
import { type DeepResearchConfig, effortHint, effortLabel, scopeLabel } from '../research'
import { Icon, Switch, cx } from '../ui'

const EFFORTS: Effort[] = ['quick', 'standard', 'thorough']
const ALL_SCOPES: SourceScope[] = ['web', 'repo', 'attachments', 'past_reports', 'plugins']

/**
 * Removable Deep Research composer pill (`Deep research · Standard ▾ ×`) added
 * from the composer's `+` menu, with a compact options popover for effort,
 * source scopes, collaborative planning toggle, and sandbox isolation notice.
 */
export function DeepResearchChip({
  config,
  onChange,
  onRemove,
  hasRepo,
  workspace,
  offline = false,
}: {
  config: DeepResearchConfig
  onChange: (next: DeepResearchConfig) => void
  onRemove: () => void
  hasRepo: boolean
  workspace?: WorkspaceView
  offline?: boolean
}) {
  const [open, setOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const localOnly = Boolean(workspace?.effective.local_only) || offline
  const sandboxOn =
    workspace?.effective.research?.sandbox_web_workers ?? workspace?.workspace.defaults.research?.sandbox_web_workers ?? true
  const availableScopes = ALL_SCOPES.filter((scope) => (scope === 'repo' ? hasRepo : true))

  useEffect(() => {
    if (!open) return undefined
    const close = (event: MouseEvent) => {
      if (root.current && !root.current.contains(event.target as Node)) setOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false)
    }
    document.addEventListener('mousedown', close)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', close)
      document.removeEventListener('keydown', onKey)
    }
  }, [open])

  const toggleScope = (scope: SourceScope) => {
    if (scope === 'web' && localOnly) return
    const exists = config.sources.includes(scope)
    if (exists && config.sources.length <= 1) return
    const next = exists ? config.sources.filter((s) => s !== scope) : [...config.sources, scope]
    onChange({ ...config, sources: next })
  }

  return (
    <div ref={root} className="relative inline-flex items-center">
      <div
        data-testid="deep-research-chip"
        className="inline-flex h-7 items-center overflow-hidden rounded-sm border border-accent/40 bg-accent-tint text-xs text-accent-fg max-md:min-h-9"
      >
        <button
          type="button"
          aria-expanded={open}
          aria-haspopup="dialog"
          onClick={() => setOpen((was) => !was)}
          className="inline-flex h-full items-center gap-1.5 px-2 font-medium hover:bg-accent/10"
        >
          <Icon name="compass" className="h-3.5 w-3.5 shrink-0" />
          <span>Deep research</span>
          <span className="text-fg-2">·</span>
          <span>{effortLabel(config.effort)}</span>
          <Icon name="chevronDown" className={cx('h-3 w-3 transition-transform', open && 'rotate-180')} />
        </button>
        <button
          type="button"
          aria-label="Remove deep research"
          title="Remove deep research"
          onClick={onRemove}
          className="inline-flex h-full items-center justify-center border-l border-accent/25 px-1.5 text-fg-2 hover:bg-accent/15 hover:text-fg-1"
        >
          <Icon name="x" className="h-3 w-3" />
        </button>
      </div>

      {open && (
        <div
          role="dialog"
          aria-label="Deep research options"
          className="absolute top-full left-0 z-30 mt-1.5 flex w-[340px] max-w-[calc(100vw-2rem)] flex-col gap-3 rounded-md border border-line bg-elevated p-3.5 text-left text-fg-1 shadow-overlay"
        >
          <div className="flex flex-col gap-1.5">
            <span className="font-mono text-2xs tracking-[0.08em] text-fg-2 uppercase">Effort</span>
            <div role="radiogroup" aria-label="Research effort" className="grid grid-cols-3 gap-1 rounded-sm bg-surface-1 p-0.5">
              {EFFORTS.map((tier) => (
                <button
                  key={tier}
                  type="button"
                  role="radio"
                  aria-checked={config.effort === tier}
                  onClick={() => onChange({ ...config, effort: tier })}
                  className={cx(
                    'rounded-sm px-2 py-1 text-xs font-medium transition-colors max-md:min-h-9',
                    config.effort === tier ? 'bg-elevated text-fg-1 shadow-xs' : 'text-fg-2 hover:text-fg-1',
                  )}
                >
                  {effortLabel(tier)}
                </button>
              ))}
            </div>
            <span className="text-2xs text-fg-3">{effortHint(config.effort)}</span>
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="font-mono text-2xs tracking-[0.08em] text-fg-2 uppercase">Sources</span>
            <div className="flex flex-wrap gap-1.5">
              {availableScopes.map((scope) => {
                const disabled = scope === 'web' && localOnly
                const active = !disabled && config.sources.includes(scope)
                return (
                  <button
                    key={scope}
                    type="button"
                    disabled={disabled}
                    aria-pressed={active}
                    onClick={() => toggleScope(scope)}
                    className={cx(
                      'inline-flex items-center gap-1 rounded-sm border px-2 py-1 text-xs transition-colors max-md:min-h-9',
                      disabled
                        ? 'cursor-not-allowed border-line-subtle bg-surface-1 text-fg-3 opacity-60'
                        : active
                          ? 'border-accent/50 bg-accent-tint font-medium text-accent-fg'
                          : 'border-line bg-surface-1 text-fg-2 hover:border-line-strong hover:text-fg-1',
                    )}
                  >
                    {active && <Icon name="check" className="h-3 w-3" />}
                    {scopeLabel(scope)}
                  </button>
                )
              })}
            </div>
          </div>

          <div className="flex items-center justify-between gap-2 border-t border-line-subtle pt-2.5">
            <div className="flex flex-col">
              <span className="text-xs font-medium text-fg-1">Review plan first</span>
              <span className="text-2xs text-fg-3">Edit sub-questions before parallel workers run</span>
            </div>
            <Switch
              label="Review plan first"
              on={config.reviewPlan}
              onChange={(reviewPlan) => onChange({ ...config, reviewPlan })}
            />
          </div>

          <div className="flex items-start justify-between gap-2 border-t border-line-subtle pt-2.5 text-2xs text-fg-2">
            <span className="flex items-start gap-1.5">
              <Icon
                name={localOnly ? 'lock' : sandboxOn ? 'shieldCheck' : 'shieldAlert'}
                className={cx('mt-0.5 h-3.5 w-3.5 shrink-0', localOnly ? 'text-fg-2' : sandboxOn ? 'text-ok' : 'text-warn')}
              />
              <span>
                {localOnly
                  ? 'Local only · web search off; reads repo, attachments, and past reports.'
                  : sandboxOn
                    ? 'Web workers run isolated in Silt sandbox with no repo mount or private plugins.'
                    : 'Web worker sandboxing is off for this workspace.'}
              </span>
            </span>
            <Link
              to="/settings/$section"
              params={{ section: 'research' }}
              onClick={() => setOpen(false)}
              className="shrink-0 text-accent-fg hover:text-fg-1"
            >
              Settings
            </Link>
          </div>
        </div>
      )}
    </div>
  )
}
