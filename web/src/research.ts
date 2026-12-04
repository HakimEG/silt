import { useQuery } from '@tanstack/react-query'
import {
  api,
  type ClaimVerdict,
  type Effort,
  type ReportDocument,
  type ResearchRunView,
  type ResearchStage,
  type SourceScope,
} from './api'
import { keys } from './query'
import { hosted } from './served'

/** All deep research runs known to this daemon; empty in hosted mode. */
export function useResearchRuns(): ResearchRunView[] {
  const { data } = useQuery({
    queryKey: keys.research,
    queryFn: api.research,
    enabled: !hosted(),
    staleTime: 10_000,
  })
  return data ?? []
}

/** The research runs whose parent thread is `thread`, newest last. */
export function runsOfThread(runs: ResearchRunView[], thread: string): ResearchRunView[] {
  return runs.filter((run) => run.thread === thread)
}

/** Set of child worker thread IDs across all runs, so the sidebar can fold them under their parent thread. */
export function researchWorkerThreads(runs: ResearchRunView[]): Map<string, { run: ResearchRunView; workerId: string }> {
  const map = new Map<string, { run: ResearchRunView; workerId: string }>()
  for (const run of runs) {
    for (const worker of run.workers) {
      if (worker.thread) map.set(worker.thread, { run, workerId: worker.id })
    }
  }
  return map
}

export function isResearchActive(stage: ResearchStage): boolean {
  return stage === 'scoping' || stage === 'investigating' || stage === 'synthesizing' || stage === 'verifying'
}

export function effortLabel(effort: Effort): string {
  switch (effort) {
    case 'quick':
      return 'Quick'
    case 'standard':
      return 'Standard'
    case 'thorough':
      return 'Thorough'
  }
}

export function effortHint(effort: Effort): string {
  switch (effort) {
    case 'quick':
      return '1–2 workers · deterministic checks'
    case 'standard':
      return '3–5 workers · counter-evidence + Critic'
    case 'thorough':
      return '6–8 workers · deep cross-model audit'
  }
}

export function scopeLabel(scope: SourceScope): string {
  switch (scope) {
    case 'web':
      return 'Web'
    case 'repo':
      return 'Repo'
    case 'attachments':
      return 'Attachments'
    case 'past_reports':
      return 'Past reports'
    case 'plugins':
      return 'Plugins'
  }
}

export function verdictLabel(verdict: ClaimVerdict): string {
  switch (verdict) {
    case 'verified':
      return 'Verified'
    case 'partial':
      return 'Partial'
    case 'contradicted':
      return 'Contradicted'
    case 'unverified':
      return 'Unverified'
    case 'broken':
      return 'Broken'
  }
}

export function stageLabel(stage: ResearchStage): string {
  switch (stage) {
    case 'scoping':
      return 'Drafting plan'
    case 'awaiting_plan':
      return 'Plan to approve'
    case 'investigating':
      return 'Investigating'
    case 'synthesizing':
      return 'Synthesizing report'
    case 'verifying':
      return 'Verifying claims'
    case 'done':
      return 'Complete'
    case 'failed':
      return 'Failed'
    case 'stopped':
      return 'Stopped'
  }
}

/** Parses a `report` artifact JSON payload safely; returns `null` if invalid. */
export function parseReport(text: string): ReportDocument | null {
  try {
    const parsed = JSON.parse(text) as Partial<ReportDocument>
    if (!parsed || typeof parsed !== 'object' || typeof parsed.title !== 'string' || !Array.isArray(parsed.sections)) {
      return null
    }
    return {
      title: parsed.title,
      summary: parsed.summary ?? null,
      effort: parsed.effort ?? 'standard',
      duration_ms: parsed.duration_ms ?? 0,
      lead_model: parsed.lead_model ?? null,
      verifier_model: parsed.verifier_model ?? null,
      run_id: parsed.run_id ?? null,
      plan_coverage: Array.isArray(parsed.plan_coverage) ? parsed.plan_coverage : [],
      sections: parsed.sections,
      sources_used: Array.isArray(parsed.sources_used) ? parsed.sources_used : [],
      sources_reviewed: Array.isArray(parsed.sources_reviewed) ? parsed.sources_reviewed : [],
      claims: Array.isArray(parsed.claims) ? parsed.claims : [],
    }
  } catch {
    return null
  }
}

/** Renders a `ReportDocument` into footnoted Markdown for local download or clipboard copy. */
export function reportToMarkdown(doc: ReportDocument): string {
  const lines: string[] = [`# ${doc.title}`, '']
  if (doc.summary) {
    lines.push(`> ${doc.summary}`, '')
  }
  const claimMap = new Map(doc.claims.map((claim) => [claim.id, claim]))
  const citeSuffix = (ids: string[]) => {
    if (!ids.length) return ''
    const refs: string[] = []
    for (const cid of ids) {
      const claim = claimMap.get(cid)
      const targets = claim ? claim.source_ids : [cid]
      for (const sid of targets) {
        const tag = `[^${sid}]`
        if (!refs.includes(tag)) refs.push(tag)
      }
    }
    return refs.length ? ` ${refs.join('')}` : ''
  }

  for (const section of doc.sections) {
    const hashes = '#'.repeat(Math.max(2, Math.min(4, section.level || 2)))
    lines.push(`${hashes} ${section.heading}`, '')
    for (const block of section.blocks) {
      switch (block.type) {
        case 'paragraph':
          lines.push(`${block.text.trim()}${citeSuffix(block.citations ?? [])}`, '')
          break
        case 'list':
          block.items.forEach((item, idx) => {
            const prefix = block.ordered ? `${idx + 1}. ` : '- '
            const lead = item.lead ? `**${item.lead}:** ` : ''
            lines.push(`${prefix}${lead}${item.text.trim()}${citeSuffix(item.citations ?? [])}`)
          })
          lines.push('')
          break
        case 'diagram':
          lines.push(
            `### ${block.title}`,
            '',
            '```' + (block.format === 'svg' ? 'svg' : 'mermaid'),
            block.source.trim(),
            '```',
            '',
          )
          if (block.caption) lines.push(`_${block.caption}_`, '')
          break
        case 'chart':
          lines.push(`### ${block.title}`, '')
          for (const panel of block.panels) {
            lines.push(`**${panel.title}**`, '| Item | Value |', '|---|---|')
            for (const bar of panel.bars) lines.push(`| ${bar.label} | ${bar.display ?? bar.value} |`)
            lines.push('')
          }
          if (block.caption) lines.push(`_${block.caption}_`, '')
          break
        case 'table':
          if (block.title) lines.push(`**${block.title}**`, '')
          lines.push(`| ${block.headers.join(' | ')} |`, `|${block.headers.map(() => '---').join('|')}|`)
          for (const row of block.rows) lines.push(`| ${row.join(' | ')} |`)
          lines.push('')
          if (block.caption) lines.push(`_${block.caption}_`, '')
          break
        case 'callout':
          lines.push(`> **${block.title}:** ${block.text.trim()}`, '')
          break
      }
    }
  }
  if (doc.sources_used.length > 0) {
    lines.push('## Sources used in the report', '')
    for (const src of doc.sources_used) {
      lines.push(`[^${src.id}]: **${src.domain}** — [${src.title}](${src.url})`)
    }
    lines.push('')
  }
  if (doc.sources_reviewed.length > 0) {
    lines.push('## Sources reviewed but not used', '')
    for (const src of doc.sources_reviewed) {
      lines.push(`- **${src.domain}** — [${src.title}](${src.url})${src.reason ? ` (${src.reason})` : ''}`)
    }
    lines.push('')
  }
  return lines.join('\n')
}

export type DerivativeKind = 'slides' | 'data' | 'html' | 'sheet' | 'doc'

/** Builds a clear prompt asking the thread's agent to spin off a derivative Silt artifact from a `report`. */
export function derivativePrompt(artifactId: string, title: string, target: DerivativeKind): string {
  const describe: Record<DerivativeKind, string> = {
    slides: 'an executive slide deck (`kind: "slides"`) distilling the headline findings, diagrams, and charts',
    data: 'a sourced Data page (`kind: "data"`) featuring the report’s headline metrics, charts, and tables',
    html: 'an interactive HTML dashboard/webpage (`kind: "html"`) exploring the report’s comparisons and metrics',
    sheet: 'a structured comparison spreadsheet (`kind: "sheet"`) with the report’s tables and quantitative figures',
    doc: 'a collaborative Markdown document (`kind: "doc"`) initialized with the report’s full prose and citations',
  }
  return `Read report artifact ${artifactId} ("${title}") using silt_artifact_read, call silt_artifact_guide for kind "${target}", and create ${describe[target]} using silt_artifact. Preserve all verified figures and cite source URLs accurately.`
}

export interface DeepResearchConfig {
  effort: Effort
  sources: SourceScope[]
  reviewPlan: boolean
}

export function defaultDeepResearchConfig(hasRepo: boolean, offline: boolean): DeepResearchConfig {
  const sources: SourceScope[] = []
  if (!offline) sources.push('web')
  if (hasRepo) sources.push('repo')
  sources.push('attachments', 'past_reports')
  return { effort: 'standard', sources, reviewPlan: true }
}
