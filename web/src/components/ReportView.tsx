import { useEffect, useId, useMemo, useRef, useState } from 'react'
import {
  api,
  type ChartBar,
  type ClaimAudit,
  type ClaimVerdict,
  type ReportBlock,
  type ReportDocument,
  type ReportSourceUsed,
} from '../api'
import { svgUrl } from '../artifacts'
import { mermaidSvg } from '../mermaid'
import { message } from '../query'
import { type DerivativeKind, effortLabel, parseReport, reportToMarkdown, verdictLabel } from '../research'
import { hosted } from '../served'
import { useShownTheme } from '../theme'
import { Button, Icon, Menu, cx, toast } from '../ui'

const TONE_BAR: Record<string, string> = {
  accent: 'bg-[var(--accent)]',
  series: 'bg-[var(--accent-fg)]/80',
  best: 'bg-[var(--ok)]',
  muted: 'bg-fg-3/50',
}

const TONE_SWATCH: Record<string, string> = {
  accent: 'bg-[var(--accent)]',
  series: 'bg-[var(--accent-fg)]/80',
  best: 'bg-[var(--ok)]',
  muted: 'bg-fg-3/60',
}

function verdictBadgeClass(verdict: ClaimVerdict): string {
  switch (verdict) {
    case 'verified':
      return 'bg-ok/15 text-ok'
    case 'partial':
    case 'unverified':
      return 'bg-warn/15 text-warn-fg'
    case 'broken':
    case 'contradicted':
      return 'bg-danger/15 text-danger'
  }
}

function domainInitial(domain: string): string {
  const clean = domain.replace(/^www\./, '').trim()
  return (clean[0] ?? 'S').toUpperCase()
}

/**
 * Editorial `report` artifact viewer (ADR 0164):
 * - Calm single-column reading experience (~760px centered prose)
 * - Quiet inline `⌄` citation disclosures expanding bound source + quote + verdict
 * - Framed Mermaid & sanitized SVG figures
 * - Interactive multi-panel horizontal bar charts (hover/click to compare across panels)
 * - Collapsible `Sources used in the report` and `Sources reviewed but not used`
 * - Top toolbar with `Contents ▾`, Verification pill (opening audit drawer),
 *   `Share & export ▾`, and `Create ▾` derivative artifact menu.
 */
export function ReportView({
  text,
  artifactId,
  version,
  canSaveToRepo = false,
  onDerive,
  onReverify,
  onShare,
}: {
  text: string
  artifactId: string
  version: number
  canSaveToRepo?: boolean
  onDerive?: (kind: DerivativeKind) => void
  onReverify?: (doc: ReportDocument) => void
  onShare?: () => void
}) {
  const doc = useMemo(() => parseReport(text), [text])
  const [contentsOpen, setContentsOpen] = useState(false)
  const [auditOpen, setAuditOpen] = useState(false)
  const [auditFilter, setAuditFilter] = useState<'all' | ClaimVerdict>('all')
  const [usedOpen, setUsedOpen] = useState(true)
  const [reviewedOpen, setReviewedOpen] = useState(false)
  const [savingRepo, setSavingRepo] = useState(false)
  const contentsRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!contentsOpen) return undefined
    const close = (event: MouseEvent) => {
      if (contentsRef.current && !contentsRef.current.contains(event.target as Node)) setContentsOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setContentsOpen(false)
    }
    document.addEventListener('mousedown', close)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', close)
      document.removeEventListener('keydown', onKey)
    }
  }, [contentsOpen])

  if (!doc) {
    return (
      <pre className="h-full overflow-auto p-6 font-mono text-xs whitespace-pre-wrap text-fg-2" data-testid="report-invalid">
        {text}
      </pre>
    )
  }

  const claimById = new Map(doc.claims.map((c) => [c.id, c]))
  const sourceById = new Map(doc.sources_used.map((s) => [s.id, s]))

  const totalClaims = doc.claims.length
  const verifiedClaims = doc.claims.filter((c) => c.verdict === 'verified').length
  const brokenClaims = doc.claims.filter((c) => c.verdict === 'broken' || c.verdict === 'contradicted').length
  const partialClaims = doc.claims.filter((c) => c.verdict === 'partial' || c.verdict === 'unverified').length

  const copyMarkdown = () => {
    const md = reportToMarkdown(doc)
    void navigator.clipboard
      .writeText(md)
      .then(() => toast('Report copied as Markdown', 'ok'))
      .catch(() => toast('Could not copy to clipboard', 'danger'))
  }

  const downloadMarkdown = () => {
    const md = reportToMarkdown(doc)
    const blob = new Blob([md], { type: 'text/markdown;charset=utf-8' })
    const url = URL.createObjectURL(blob)
    const slug = doc.title
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
    const a = document.createElement('a')
    a.href = url
    a.download = `${slug || 'research-report'}-v${version}.md`
    a.click()
    URL.revokeObjectURL(url)
  }

  const saveToRepo = () => {
    if (!doc.run_id) return
    setSavingRepo(true)
    api
      .researchSaveToRepo(doc.run_id)
      .then((saved) => toast(`Saved report to ${saved.path}`, 'ok'))
      .catch((error: unknown) => toast(message(error), 'danger'))
      .finally(() => setSavingRepo(false))
  }

  const jumpTo = (id: string) => {
    setContentsOpen(false)
    document.getElementById(`report-sec-${artifactId}-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' })
  }

  const filteredClaims = auditFilter === 'all' ? doc.claims : doc.claims.filter((claim) => claim.verdict === auditFilter)

  return (
    <div className="relative flex h-full flex-col overflow-hidden bg-bg text-fg-1" data-testid="report-view">
      {/* Calm editorial toolbar */}
      <header className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-line-subtle bg-elevated px-4 py-2 text-xs">
        <div className="flex min-w-0 items-center gap-2">
          <span className="truncate font-medium text-fg-1">{doc.title}</span>
          <span className="shrink-0 rounded-sm bg-surface-1 px-1.5 py-0.5 font-mono text-2xs text-fg-3">v{version}</span>
          <span className="hidden shrink-0 font-mono text-2xs text-fg-3 sm:inline">
            {effortLabel(doc.effort)} · {doc.sources_used.length} sources
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {/* Contents + Plan Coverage dropdown */}
          <div ref={contentsRef} className="relative">
            <button
              type="button"
              aria-expanded={contentsOpen}
              onClick={() => setContentsOpen((was) => !was)}
              className="inline-flex h-7 items-center gap-1 rounded-sm px-2 text-xs text-fg-2 hover:bg-surface-2 hover:text-fg-1 max-md:min-h-10"
            >
              Contents
              <Icon name="chevronDown" className={cx('h-3 w-3 transition-transform', contentsOpen && 'rotate-180')} />
            </button>
            {contentsOpen && (
              <div
                role="dialog"
                aria-label="Report contents and plan coverage"
                className="absolute top-full right-0 z-30 mt-1 flex max-h-[70vh] w-72 max-w-[calc(100vw-2rem)] flex-col gap-3 overflow-y-auto rounded-md border border-line bg-elevated p-3 shadow-overlay"
              >
                <div className="flex flex-col gap-0.5">
                  <span className="px-1.5 pb-1 font-mono text-2xs tracking-[0.08em] text-fg-3 uppercase">Sections</span>
                  {doc.sections.map((section) => (
                    <button
                      key={section.id}
                      type="button"
                      onClick={() => jumpTo(section.id)}
                      className={cx(
                        'truncate rounded-sm px-2 py-1 text-left text-xs text-fg-2 hover:bg-surface-2 hover:text-fg-1',
                        section.level > 2 && 'pl-4 text-fg-3',
                      )}
                    >
                      {section.heading}
                    </button>
                  ))}
                </div>
                {(doc.plan_coverage ?? []).length > 0 && (
                  <div className="flex flex-col gap-1 border-t border-line-subtle pt-2.5">
                    <span className="px-1.5 font-mono text-2xs tracking-[0.08em] text-fg-3 uppercase">Plan coverage</span>
                    {(doc.plan_coverage ?? []).map((cov) => (
                      <div key={cov.id} className="flex items-start gap-1.5 px-1.5 py-0.5 text-2xs">
                        <Icon
                          name={cov.status === 'covered' ? 'check' : 'alert'}
                          className={cx(
                            'mt-0.5 h-3 w-3 shrink-0',
                            cov.status === 'covered' ? 'text-ok' : cov.status === 'partial' ? 'text-warn' : 'text-danger',
                          )}
                        />
                        <span className="text-fg-2">{cov.question || cov.id}</span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>

          {/* Compact Verification Pill -> opens on-demand audit drawer */}
          {totalClaims > 0 && (
            <button
              type="button"
              data-testid="report-verify-pill"
              aria-expanded={auditOpen}
              onClick={() => setAuditOpen((was) => !was)}
              className={cx(
                'inline-flex h-7 items-center gap-1.5 rounded-sm border px-2 font-mono text-2xs transition-colors max-md:min-h-10',
                brokenClaims > 0
                  ? 'border-danger/40 bg-danger/10 text-danger hover:bg-danger/15'
                  : partialClaims > 0
                    ? 'border-warn/40 bg-warn/10 text-warn-fg hover:bg-warn/15'
                    : 'border-ok/35 bg-ok/10 text-ok hover:bg-ok/15',
              )}
            >
              <Icon name={brokenClaims > 0 ? 'alert' : 'check'} className="h-3 w-3" />
              <span>
                {verifiedClaims}/{totalClaims} verified
              </span>
              <Icon name="chevronDown" className={cx('h-3 w-3 transition-transform', auditOpen && 'rotate-180')} />
            </button>
          )}

          {/* Share & Export menu */}
          <Menu
            label="Share and export report"
            align="right"
            trigger={
              <span className="inline-flex h-7 items-center gap-1 rounded-sm px-2 text-xs text-fg-2 hover:bg-surface-2 hover:text-fg-1 max-md:min-h-10">
                Share & export
                <Icon name="chevronDown" className="h-3 w-3" />
              </span>
            }
            items={[
              ...(onShare ? [{ label: 'Share link', icon: 'link' as const, onSelect: onShare }] : []),
              { label: 'Copy as Markdown', icon: 'copy' as const, onSelect: copyMarkdown },
              { label: 'Download Markdown (.md)', icon: 'download' as const, onSelect: downloadMarkdown },
              { label: 'Print / Save PDF', icon: 'file' as const, onSelect: () => window.print() },
              ...(!hosted() && canSaveToRepo && doc.run_id
                ? [
                    {
                      label: savingRepo ? 'Saving to docs/research/…' : 'Save to docs/research/',
                      icon: 'folder' as const,
                      disabled: savingRepo,
                      onSelect: saveToRepo,
                    },
                  ]
                : []),
            ]}
          />

          {/* Primary Create derivative Silt artifacts menu */}
          {onDerive && !hosted() && (
            <Menu
              label="Create from report"
              align="right"
              trigger={
                <span className="inline-flex h-7 items-center gap-1 rounded-sm bg-accent px-2.5 text-xs font-medium text-accent-on hover:opacity-90 max-md:min-h-10">
                  Create
                  <Icon name="chevronDown" className="h-3 w-3" />
                </span>
              }
              items={[
                { label: 'Slide deck', icon: 'play' as const, onSelect: () => onDerive('slides') },
                { label: 'Data page', icon: 'list' as const, onSelect: () => onDerive('data') },
                { label: 'Interactive webpage', icon: 'code' as const, onSelect: () => onDerive('html') },
                { label: 'Comparison spreadsheet', icon: 'grid' as const, onSelect: () => onDerive('sheet') },
                { label: 'Edit collaboratively (Doc)', icon: 'edit' as const, onSelect: () => onDerive('doc') },
              ]}
            />
          )}
        </div>
      </header>

      {/* Main editorial reading scroll area */}
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-8 md:px-10 md:py-10">
        <article className="mx-auto flex w-full max-w-[760px] flex-col gap-6">
          <div className="flex flex-col gap-2.5">
            <h1 className="text-display leading-tight font-semibold tracking-[-0.02em] text-fg-1 max-md:text-xl">{doc.title}</h1>
            {doc.summary && <p className="text-base leading-relaxed text-fg-2">{doc.summary}</p>}
            {(doc.lead_model || doc.verifier_model) && (
              <p className="font-mono text-2xs text-fg-3">
                {[
                  doc.lead_model ? `Synthesized by ${doc.lead_model}` : null,
                  doc.verifier_model ? `Verified by ${doc.verifier_model}` : null,
                ]
                  .filter(Boolean)
                  .join(' · ')}
              </p>
            )}
          </div>

          {doc.sections.map((section) => (
            <section key={section.id} id={`report-sec-${artifactId}-${section.id}`} className="flex flex-col gap-4 scroll-mt-6">
              {section.level <= 2 ? (
                <h2 className="mt-2 text-xl leading-snug font-semibold tracking-[-0.015em] text-fg-1">{section.heading}</h2>
              ) : (
                <h3 className="mt-1 text-base leading-snug font-semibold text-fg-1">{section.heading}</h3>
              )}
              {section.blocks.map((block, bIdx) => (
                <ReportBlockView key={`${section.id}-${bIdx}`} block={block} claimById={claimById} sourceById={sourceById} />
              ))}
            </section>
          ))}

          {/* Collapsible Sources used in the report */}
          {doc.sources_used.length > 0 && (
            <section aria-label="Sources used in the report" className="mt-6 border-t border-line pt-5">
              <button
                type="button"
                aria-expanded={usedOpen}
                onClick={() => setUsedOpen((was) => !was)}
                className="flex items-center gap-2 text-sm font-medium text-fg-1 hover:text-accent-fg"
              >
                <span>Sources used in the report ({doc.sources_used.length})</span>
                <Icon name="chevronDown" className={cx('h-4 w-4 text-fg-2 transition-transform', usedOpen && 'rotate-180')} />
              </button>
              {usedOpen && (
                <ul className="mt-3 flex flex-col gap-2">
                  {doc.sources_used.map((src) => (
                    <li key={src.id} className="flex items-center gap-2.5 rounded-sm px-1.5 py-1 text-sm hover:bg-surface-1">
                      <span className="grid h-6 w-6 shrink-0 place-items-center rounded-full border border-line bg-surface-1 font-mono text-2xs font-medium text-fg-2">
                        {domainInitial(src.domain)}
                      </span>
                      <span className="min-w-0 flex-1 truncate">
                        <span className="font-medium text-fg-1">{src.domain}</span>
                        {src.title && src.title !== src.domain && <span className="ml-2 text-fg-2">{src.title}</span>}
                      </span>
                      {src.status !== 'ok' && (
                        <span className="shrink-0 rounded-sm bg-warn/15 px-1.5 py-0.5 font-mono text-2xs text-warn-fg">
                          {src.status}
                        </span>
                      )}
                      {src.url.startsWith('http') ? (
                        <a
                          href={src.url}
                          target="_blank"
                          rel="noreferrer"
                          aria-label={`Open ${src.domain}`}
                          className="shrink-0 rounded-sm p-1 text-fg-3 hover:text-accent-fg"
                        >
                          <Icon name="external" className="h-3.5 w-3.5" />
                        </a>
                      ) : (
                        <span className="shrink-0 font-mono text-2xs text-fg-3">{src.id}</span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
            </section>
          )}

          {/* Collapsible Sources reviewed but not used */}
          {doc.sources_reviewed.length > 0 && (
            <section aria-label="Sources reviewed but not used" className="border-t border-line-subtle pt-4">
              <button
                type="button"
                aria-expanded={reviewedOpen}
                onClick={() => setReviewedOpen((was) => !was)}
                className="flex items-center gap-2 text-xs font-medium text-fg-2 hover:text-fg-1"
              >
                <span>Sources reviewed but not used ({doc.sources_reviewed.length})</span>
                <Icon name="chevronDown" className={cx('h-3.5 w-3.5 transition-transform', reviewedOpen && 'rotate-180')} />
              </button>
              {reviewedOpen && (
                <ul className="mt-2.5 flex flex-col gap-1.5 text-xs text-fg-2">
                  {doc.sources_reviewed.map((src) => (
                    <li key={src.id} className="flex flex-wrap items-center gap-2 rounded-sm bg-surface-1 px-2.5 py-1.5">
                      <span className="font-medium text-fg-1">{src.domain}</span>
                      <span className="min-w-0 flex-1 truncate">{src.title || src.url}</span>
                      {src.status !== 'ok' && (
                        <span className="rounded-sm bg-warn/15 px-1.5 py-0.5 font-mono text-2xs text-warn-fg">{src.status}</span>
                      )}
                      {src.reason && <span className="text-2xs text-fg-3">{src.reason}</span>}
                    </li>
                  ))}
                </ul>
              )}
            </section>
          )}
        </article>
      </div>

      {/* On-demand Verification & Claim Audit slide-over drawer */}
      {auditOpen && (
        <aside
          role="dialog"
          aria-label="Verification and claim audit"
          data-testid="report-audit-drawer"
          className="absolute inset-y-0 right-0 z-30 flex w-[380px] max-w-full flex-col border-l border-line bg-elevated shadow-overlay"
        >
          <div className="flex items-center justify-between gap-2 border-b border-line-subtle px-4 py-3">
            <div>
              <h2 className="text-sm font-medium text-fg-1">Verification & claim audit</h2>
              <p className="font-mono text-2xs text-fg-2">
                {verifiedClaims}/{totalClaims} verified
                {partialClaims > 0 ? ` · ${partialClaims} partial/unverified` : ''}
                {brokenClaims > 0 ? ` · ${brokenClaims} broken` : ''}
              </p>
            </div>
            <button
              type="button"
              aria-label="Close audit drawer"
              onClick={() => setAuditOpen(false)}
              className="rounded-sm p-1 text-fg-2 hover:bg-surface-2 hover:text-fg-1"
            >
              <Icon name="x" className="h-4 w-4" />
            </button>
          </div>

          <div className="flex flex-wrap gap-1 border-b border-line-subtle px-4 py-2 text-2xs">
            {(['all', 'verified', 'partial', 'broken', 'unverified'] as const).map((filter) => (
              <button
                key={filter}
                type="button"
                aria-pressed={auditFilter === filter}
                onClick={() => setAuditFilter(filter)}
                className={cx(
                  'rounded-sm px-2 py-1 font-medium capitalize',
                  auditFilter === filter ? 'bg-accent-tint text-accent-fg' : 'text-fg-2 hover:bg-surface-2',
                )}
              >
                {filter}
              </button>
            ))}
          </div>

          <div className="min-h-0 flex-1 overflow-y-auto p-4">
            <ul className="flex flex-col gap-2.5">
              {filteredClaims.map((claim) => (
                <li
                  key={claim.id}
                  className="flex flex-col gap-1.5 rounded-md border border-line-subtle bg-surface-1 p-3 text-xs"
                >
                  <div className="flex items-start justify-between gap-2">
                    <span className="font-medium text-fg-1">{claim.claim}</span>
                    <span
                      className={cx('shrink-0 rounded-sm px-1.5 py-0.5 font-mono text-2xs', verdictBadgeClass(claim.verdict))}
                    >
                      {verdictLabel(claim.verdict)}
                    </span>
                  </div>
                  {claim.quote && (
                    <blockquote className="border-l-2 border-line-strong pl-2.5 text-2xs italic text-fg-2">
                      “{claim.quote}”
                      {claim.quote_matched && <span className="ml-1.5 font-mono text-ok not-italic">quote matched</span>}
                    </blockquote>
                  )}
                  {claim.note && <p className="text-2xs text-fg-3">{claim.note}</p>}
                  {claim.source_ids.length > 0 && (
                    <div className="flex flex-wrap gap-1.5 pt-0.5">
                      {claim.source_ids.map((sid) => {
                        const src = sourceById.get(sid)
                        return src && src.url.startsWith('http') ? (
                          <a
                            key={sid}
                            href={src.url}
                            target="_blank"
                            rel="noreferrer"
                            className="inline-flex items-center gap-1 rounded-sm bg-elevated px-1.5 py-0.5 font-mono text-2xs text-accent-fg hover:underline"
                          >
                            {src.domain}
                            <Icon name="external" className="h-2.5 w-2.5" />
                          </a>
                        ) : (
                          <span key={sid} className="rounded-sm bg-elevated px-1.5 py-0.5 font-mono text-2xs text-fg-2">
                            {src?.domain ?? sid}
                          </span>
                        )
                      })}
                    </div>
                  )}
                </li>
              ))}
              {filteredClaims.length === 0 && (
                <li className="py-6 text-center text-xs text-fg-3">No claims match this filter.</li>
              )}
            </ul>
          </div>

          {onReverify && !hosted() && (
            <div className="flex items-center justify-end border-t border-line-subtle px-4 py-2.5">
              <Button size="sm" variant="ghost" onClick={() => onReverify(doc)}>
                <Icon name="reload" className="h-3.5 w-3.5" />
                Re-verify with agent
              </Button>
            </div>
          )}
        </aside>
      )}
    </div>
  )
}

function CitationDisclosure({
  citations,
  claimById,
  sourceById,
}: {
  citations: string[]
  claimById: Map<string, ClaimAudit>
  sourceById: Map<string, ReportSourceUsed>
}) {
  const [open, setOpen] = useState(false)
  if (citations.length === 0) return null

  const claims: ClaimAudit[] = []
  const directSources: ReportSourceUsed[] = []
  for (const id of citations) {
    const claim = claimById.get(id)
    if (claim) {
      claims.push(claim)
    } else {
      const src = sourceById.get(id)
      if (src) directSources.push(src)
    }
  }
  if (claims.length === 0 && directSources.length === 0) return null

  return (
    <>
      <button
        type="button"
        aria-expanded={open}
        aria-label="Inspect cited sources"
        title="Inspect cited sources"
        onClick={() => setOpen((was) => !was)}
        className={cx(
          'ml-1.5 inline-flex h-5 w-5 items-center justify-center rounded-sm align-middle text-fg-3 hover:bg-surface-2 hover:text-fg-1',
          open && 'bg-accent-tint text-accent-fg',
        )}
      >
        <Icon name="chevronDown" className={cx('h-3 w-3 transition-transform', open && 'rotate-180')} />
      </button>
      {open && (
        <div className="mt-2.5 flex flex-col gap-2 rounded-md border border-line-subtle bg-surface-1 p-3 text-xs">
          {claims.map((claim) => (
            <div key={claim.id} className="flex flex-col gap-1">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-medium text-fg-1">{claim.claim}</span>
                <span className={cx('rounded-sm px-1.5 py-0.5 font-mono text-2xs', verdictBadgeClass(claim.verdict))}>
                  {verdictLabel(claim.verdict)}
                </span>
              </div>
              {claim.quote && <p className="border-l-2 border-line-strong pl-2 text-2xs italic text-fg-2">“{claim.quote}”</p>}
              <div className="flex flex-wrap gap-1.5">
                {claim.source_ids.map((sid) => {
                  const src = sourceById.get(sid)
                  if (!src) return null
                  return src.url.startsWith('http') ? (
                    <a
                      key={sid}
                      href={src.url}
                      target="_blank"
                      rel="noreferrer"
                      className="inline-flex items-center gap-1 rounded-sm bg-elevated px-2 py-0.5 text-2xs text-accent-fg hover:underline"
                    >
                      <span className="font-medium">{src.domain}</span>
                      <span className="max-w-[240px] truncate text-fg-2">{src.title}</span>
                      <Icon name="external" className="h-2.5 w-2.5 shrink-0" />
                    </a>
                  ) : (
                    <span key={sid} className="rounded-sm bg-elevated px-2 py-0.5 font-mono text-2xs text-fg-2">
                      {src.title}
                    </span>
                  )
                })}
              </div>
            </div>
          ))}
          {directSources.map((src) => (
            <div key={src.id} className="flex items-center justify-between gap-2">
              <span className="min-w-0 truncate text-fg-1">
                <span className="font-medium">{src.domain}</span> · <span className="text-fg-2">{src.title}</span>
              </span>
              {src.url.startsWith('http') && (
                <a href={src.url} target="_blank" rel="noreferrer" className="text-accent-fg hover:underline">
                  Open
                </a>
              )}
            </div>
          ))}
        </div>
      )}
    </>
  )
}

function ReportBlockView({
  block,
  claimById,
  sourceById,
}: {
  block: ReportBlock
  claimById: Map<string, ClaimAudit>
  sourceById: Map<string, ReportSourceUsed>
}) {
  switch (block.type) {
    case 'paragraph':
      return (
        <div className="text-base leading-relaxed text-fg-1">
          <span>{block.text}</span>
          <CitationDisclosure citations={block.citations ?? []} claimById={claimById} sourceById={sourceById} />
        </div>
      )

    case 'list': {
      const Tag = block.ordered ? 'ol' : 'ul'
      return (
        <Tag
          className={cx(
            'flex flex-col gap-3 pl-5 text-base leading-relaxed text-fg-1',
            block.ordered ? 'list-decimal' : 'list-disc',
          )}
        >
          {block.items.map((item, idx) => (
            <li key={idx}>
              {item.lead && <strong className="font-semibold text-fg-1">{item.lead}: </strong>}
              <span>{item.text}</span>
              <CitationDisclosure citations={item.citations ?? []} claimById={claimById} sourceById={sourceById} />
            </li>
          ))}
        </Tag>
      )
    }

    case 'diagram':
      return <ReportDiagramBlock block={block} sourceById={sourceById} />

    case 'chart':
      return <ReportChartBlock block={block} sourceById={sourceById} />

    case 'table':
      return (
        <figure className="flex flex-col gap-2 overflow-hidden rounded-md border border-line bg-elevated p-4">
          {block.title && <figcaption className="text-sm font-medium text-fg-1">{block.title}</figcaption>}
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-left text-xs">
              <thead>
                <tr className="border-b border-line text-fg-2">
                  {block.headers.map((header, idx) => (
                    <th key={idx} className="px-2.5 py-2 font-medium">
                      {header}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, rIdx) => (
                  <tr key={rIdx} className="border-b border-line-subtle last:border-b-0">
                    {row.map((cell, cIdx) => (
                      <td key={cIdx} className="px-2.5 py-2 text-fg-1 tabular-nums">
                        {cell}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {block.caption && <p className="text-xs leading-relaxed text-fg-2">{block.caption}</p>}
          <FigureSources ids={block.sources ?? []} sourceById={sourceById} />
        </figure>
      )

    case 'callout':
      return (
        <div
          className={cx(
            'flex flex-col gap-1 rounded-md border px-4 py-3 text-sm',
            block.tone === 'warn'
              ? 'border-warn/40 bg-warn/10'
              : block.tone === 'ok'
                ? 'border-ok/35 bg-ok/10'
                : 'border-accent/35 bg-accent-tint',
          )}
        >
          <span className="font-medium text-fg-1">{block.title}</span>
          <p className="leading-relaxed text-fg-2">{block.text}</p>
        </div>
      )
  }
}

function ReportDiagramBlock({
  block,
  sourceById,
}: {
  block: Extract<ReportBlock, { type: 'diagram' }>
  sourceById: Map<string, ReportSourceUsed>
}) {
  const diagramId = useId()
  const shownTheme = useShownTheme()
  const [rendered, setRendered] = useState<string | null>(null)
  const [failed, setFailed] = useState(false)

  useEffect(() => {
    if (block.format === 'svg') return undefined
    let active = true
    void mermaidSvg(block.source, `report-${diagramId}`, shownTheme === 'dark' ? 'dark' : 'neutral')
      .then((svg) => {
        if (active) setRendered(svg)
      })
      .catch(() => {
        if (active) setFailed(true)
      })
    return () => {
      active = false
    }
  }, [block.format, block.source, diagramId, shownTheme])

  const svgSrc = block.format === 'svg' ? svgUrl(block.source) : rendered ? svgUrl(rendered) : null

  return (
    <figure className="flex flex-col gap-3 rounded-md border border-line bg-elevated p-5">
      <h3 className="text-base leading-snug font-semibold text-fg-1">{block.title}</h3>
      <div className="flex items-center justify-center overflow-x-auto rounded-sm bg-surface-1 p-4">
        {svgSrc ? (
          <img src={svgSrc} alt={block.title} className="max-h-[420px] max-w-full object-contain" />
        ) : failed ? (
          <pre className="w-full overflow-x-auto font-mono text-2xs text-fg-2">{block.source}</pre>
        ) : (
          <span className="py-8 text-xs text-fg-3">Rendering diagram…</span>
        )}
      </div>
      {block.caption && <figcaption className="text-xs leading-relaxed text-fg-2">{block.caption}</figcaption>}
      <FigureSources ids={block.sources ?? []} sourceById={sourceById} />
    </figure>
  )
}

function ReportChartBlock({
  block,
  sourceById,
}: {
  block: Extract<ReportBlock, { type: 'chart' }>
  sourceById: Map<string, ReportSourceUsed>
}) {
  const [selectedLabel, setSelectedLabel] = useState<string | null>(null)
  const [hoveredLabel, setHoveredLabel] = useState<string | null>(null)
  const activeLabel = hoveredLabel ?? selectedLabel

  return (
    <figure className="flex flex-col gap-4 rounded-md border border-line bg-elevated p-5">
      <div className="flex flex-col gap-2">
        <h3 className="text-base leading-snug font-semibold text-fg-1">{block.title}</h3>
        <div className="flex flex-wrap items-center justify-between gap-2 text-2xs text-fg-2">
          <div className="flex flex-wrap items-center gap-3">
            {(block.legend ?? []).map((item, idx) => (
              <span key={idx} className="inline-flex items-center gap-1.5">
                <span className={cx('h-2.5 w-2.5 rounded-[2px]', TONE_SWATCH[item.tone] ?? TONE_SWATCH.series)} />
                {item.label}
              </span>
            ))}
          </div>
          {block.panels.length > 1 && <span className="text-fg-3">Hover or click any row to compare across panels</span>}
        </div>
      </div>

      <div className="flex flex-col gap-5">
        {block.panels.map((panel, pIdx) => {
          const computedMax =
            panel.max && panel.max > 0 ? panel.max : Math.max(...panel.bars.map((b: ChartBar) => Math.max(0, b.value)), 1)
          return (
            <div key={pIdx} className="flex flex-col gap-2">
              <div className="flex items-baseline justify-between gap-2 border-b border-line-subtle pb-1">
                <span className="text-xs font-semibold text-fg-1">{panel.title}</span>
                {panel.scale && <span className="font-mono text-2xs text-fg-3">{panel.scale}</span>}
              </div>
              <div className="flex flex-col gap-1.5">
                {panel.bars.map((bar, bIdx) => {
                  const pct = Math.max(2, Math.min(100, (Math.max(0, bar.value) / computedMax) * 100))
                  const isHighlighted = activeLabel === bar.label
                  const isDimmed = activeLabel !== null && !isHighlighted
                  return (
                    <button
                      key={bIdx}
                      type="button"
                      onMouseEnter={() => setHoveredLabel(bar.label)}
                      onMouseLeave={() => setHoveredLabel(null)}
                      onClick={() => setSelectedLabel((cur) => (cur === bar.label ? null : bar.label))}
                      className={cx(
                        'grid grid-cols-[minmax(110px,180px)_minmax(0,1fr)_auto] items-center gap-2.5 rounded-sm px-1.5 py-0.5 text-left transition-opacity',
                        isHighlighted && 'bg-surface-1',
                        isDimmed && 'opacity-45',
                      )}
                    >
                      <span className={cx('truncate text-right text-xs', isHighlighted ? 'font-medium text-fg-1' : 'text-fg-2')}>
                        {bar.label}
                      </span>
                      <span className="h-3.5 w-full overflow-hidden rounded-[2px] bg-surface-1">
                        <span
                          className={cx('block h-full rounded-[2px] transition-all', TONE_BAR[bar.tone] ?? TONE_BAR.series)}
                          style={{ width: `${pct}%` }}
                        />
                      </span>
                      <span className="min-w-[52px] font-mono text-xs font-medium text-fg-1 tabular-nums">
                        {bar.display ?? String(bar.value)}
                      </span>
                    </button>
                  )
                })}
              </div>
            </div>
          )
        })}
      </div>

      {block.caption && <figcaption className="text-xs leading-relaxed text-fg-2">{block.caption}</figcaption>}
      <FigureSources ids={block.sources ?? []} sourceById={sourceById} />
    </figure>
  )
}

function FigureSources({ ids, sourceById }: { ids: string[]; sourceById: Map<string, ReportSourceUsed> }) {
  const matched = ids.map((id) => sourceById.get(id)).filter((s): s is ReportSourceUsed => Boolean(s))
  if (matched.length === 0) return null
  return (
    <p className="border-t border-line-subtle pt-2 text-2xs text-fg-3">
      Data sources:{' '}
      {matched.map((src, idx) => (
        <span key={src.id}>
          {idx > 0 ? ', ' : ''}
          {src.url.startsWith('http') ? (
            <a href={src.url} target="_blank" rel="noreferrer" className="text-accent-fg hover:underline">
              {src.title || src.domain}
            </a>
          ) : (
            <span>{src.title || src.domain}</span>
          )}
        </span>
      ))}
    </p>
  )
}
