import { describe, expect, test } from 'vitest'
import { defaultDeepResearchConfig, derivativePrompt, parseReport, reportToMarkdown } from './research'

const SAMPLE = JSON.stringify({
  title: 'CRDT text engines for Silt',
  summary: 'Keep silt-crdt and add shallow snapshots.',
  effort: 'standard',
  plan_coverage: [{ id: 'q1', question: 'Measure wasm32 bundle size', status: 'covered' }],
  sections: [
    {
      id: 'summary',
      heading: 'Executive summary',
      level: 2,
      blocks: [
        {
          type: 'paragraph',
          text: 'Keeping crates/silt-crdt keeps silt-wasm at 148 KB gzipped.',
          citations: ['c1'],
        },
        {
          type: 'chart',
          title: 'wasm32 bundle size',
          legend: [{ label: 'Silt current', tone: 'accent' }],
          panels: [
            {
              title: 'Bundle Size (KB)',
              scale: '0–700 KB',
              max: 700,
              bars: [
                { label: 'silt-crdt', value: 148, display: '148 KB', tone: 'accent' },
                { label: 'Loro 1.x', value: 482, display: '482 KB', tone: 'series' },
              ],
            },
          ],
          caption: 'Silt stays 3.2x smaller.',
          sources: ['s1'],
        },
      ],
    },
  ],
  sources_used: [
    {
      id: 's1',
      title: 'crates/silt-crdt/src/lib.rs',
      domain: 'crates/silt-crdt',
      url: 'repo://crates/silt-crdt/src/lib.rs',
      kind: 'repo',
      status: 'ok',
      fetched_ms: 0,
    },
  ],
  sources_reviewed: [
    {
      id: 's2',
      title: 'Paywalled benchmark',
      domain: 'example.com',
      url: 'https://example.com/bench',
      kind: 'web',
      status: 'paywalled',
      reason: 'HTTP 402',
    },
  ],
  claims: [
    {
      id: 'c1',
      claim: 'silt-wasm stays at 148 KB gzipped',
      source_ids: ['s1'],
      verdict: 'verified',
      quote: '148 KB gzipped',
      quote_matched: true,
    },
  ],
})

describe('research helpers', () => {
  test('parses valid report JSON and exports footnoted Markdown', () => {
    const doc = parseReport(SAMPLE)
    expect(doc).not.toBeNull()
    expect(doc?.title).toBe('CRDT text engines for Silt')
    const md = reportToMarkdown(doc!)
    expect(md).toContain('# CRDT text engines for Silt')
    expect(md).toContain('[^s1]')
    expect(md).toContain('## Sources used in the report')
    expect(md).toContain('## Sources reviewed but not used')
  })

  test('rejects invalid JSON gracefully', () => {
    expect(parseReport('{not json')).toBeNull()
    expect(parseReport('{}')).toBeNull()
  })

  test('defaultDeepResearchConfig strips web when offline and repo in standalone chats', () => {
    expect(defaultDeepResearchConfig(true, false).sources).toEqual(['web', 'repo', 'attachments', 'past_reports'])
    expect(defaultDeepResearchConfig(false, false).sources).toEqual(['web', 'attachments', 'past_reports'])
    expect(defaultDeepResearchConfig(true, true).sources).toEqual(['repo', 'attachments', 'past_reports'])
  })

  test('derivativePrompt references artifact id and target kind', () => {
    const prompt = derivativePrompt('a1b2c3d4e5f6', 'CRDT engines', 'slides')
    expect(prompt).toContain('a1b2c3d4e5f6')
    expect(prompt).toContain('"slides"')
  })
})
