import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, test } from 'vitest'
import { ReportView } from './ReportView'

afterEach(cleanup)

const REPORT_JSON = JSON.stringify({
  title: 'How Deep Research Tools Operate',
  summary: 'Multi-agent research trades token volume for parallel discovery and verification.',
  effort: 'standard',
  plan_coverage: [{ id: 'q1', question: 'Compare monolithic RL vs orchestrator-worker', status: 'covered' }],
  sections: [
    {
      id: 'loop',
      heading: 'The Core Operational Loop',
      level: 2,
      blocks: [
        {
          type: 'paragraph',
          text: 'Orchestrator-worker systems isolate noisy search tokens inside parallel subagents.',
          citations: ['c1'],
        },
        {
          type: 'chart',
          title: 'Benchmark Accuracy Across Systems',
          legend: [{ label: '2026 Frontier', tone: 'accent' }],
          panels: [
            {
              title: 'BrowseComp (% Accuracy)',
              scale: '0–100%',
              max: 100,
              bars: [
                { label: 'Model A', value: 89.3, display: '89.3%', tone: 'accent' },
                { label: 'Model B', value: 85.9, display: '85.9%', tone: 'series' },
              ],
            },
          ],
          caption: 'Frontier systems surpassed 85% accuracy.',
          sources: ['s1'],
        },
      ],
    },
  ],
  sources_used: [
    {
      id: 's1',
      title: 'Anthropic multi-agent research system',
      domain: 'anthropic.com',
      url: 'https://anthropic.com/research/multi-agent',
      kind: 'web',
      status: 'ok',
      http_status: 200,
      fetched_ms: 0,
    },
  ],
  sources_reviewed: [
    {
      id: 's2',
      title: 'Gated report',
      domain: 'paywalled.example',
      url: 'https://paywalled.example/post',
      kind: 'web',
      status: 'blocked',
      reason: 'HTTP 403',
    },
  ],
  claims: [
    {
      id: 'c1',
      claim: 'Parallel subagents isolate noisy search tokens',
      source_ids: ['s1'],
      verdict: 'verified',
      quote: 'independent subagents pursue distinct angles inside isolated context windows',
      quote_matched: true,
    },
  ],
})

test('renders editorial report, expands inline citation disclosure, and opens audit drawer', () => {
  render(<ReportView text={REPORT_JSON} artifactId="abc123def456" version={1} />)

  expect(screen.getByTestId('report-view')).toBeInTheDocument()
  expect(screen.getByRole('heading', { level: 1, name: 'How Deep Research Tools Operate' })).toBeInTheDocument()
  expect(screen.getByText('Benchmark Accuracy Across Systems')).toBeInTheDocument()

  // Inline citation disclosure expands on demand
  expect(screen.queryByText(/isolated context windows/)).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: 'Inspect cited sources' }))
  expect(screen.getByText(/isolated context windows/)).toBeInTheDocument()

  // Verification pill opens the on-demand claim audit drawer
  fireEvent.click(screen.getByTestId('report-verify-pill'))
  expect(screen.getByTestId('report-audit-drawer')).toBeInTheDocument()
  expect(screen.getByText('Verification & claim audit')).toBeInTheDocument()

  // Sources reviewed but not used starts collapsed and expands on click
  expect(screen.queryByText('paywalled.example')).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: /Sources reviewed but not used/ }))
  expect(screen.getByText('paywalled.example')).toBeInTheDocument()
})
