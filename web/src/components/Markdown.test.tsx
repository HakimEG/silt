import { fireEvent, render, screen, within } from '@testing-library/react'
import { expect, test, vi } from 'vitest'
import { FileLinks } from '../fileLinks'
import { Markdown } from './Markdown'

test("a message's Markdown renders, and its HTML and scripts don't", () => {
  const { container } = render(
    <Markdown
      text={[
        '**Done.** See `serve_blob` and [the docs](https://example.com).',
        '',
        '<script>window.hacked = true</script><img src=x onerror="window.hacked = true">',
        '',
        '| a | b |',
        '|---|---|',
        '| 1 | 2 |',
        '',
        '```rust',
        'fn main() {}',
        '```',
        '',
        '[bad](javascript:alert(1))',
      ].join('\n')}
    />,
  )
  expect(screen.getByText('Done.').tagName).toBe('STRONG')
  expect(screen.getByText('serve_blob').tagName).toBe('CODE')
  expect(screen.getByRole('link', { name: 'the docs' })).toHaveAttribute('rel', 'noreferrer noopener')
  expect(screen.getByRole('table')).toBeInTheDocument()
  expect(screen.getByText('rust')).toBeInTheDocument()
  expect(container.querySelector('script')).toBeNull()
  expect(container.querySelector('img')).toBeNull()
  expect(screen.getByText('bad').getAttribute('href') ?? '').not.toContain('javascript')
  expect((window as unknown as { hacked?: boolean }).hacked).toBeUndefined()
})

test("a code block's button copies just what the block holds", async () => {
  const writeText = vi.fn(() => Promise.resolve())
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
  const { container } = render(
    <Markdown text={['Here it is:', '', '```markdown', '## Why', '', 'Because.', '```', '', '```', 'plain', '```'].join('\n')} />,
  )
  const block = within(container)
  const [fenced, plain] = block.getAllByRole('button', { name: 'copy code' })
  fireEvent.click(fenced!)
  expect(writeText).toHaveBeenLastCalledWith('## Why\n\nBecause.')
  expect(await block.findByRole('button', { name: 'copied' })).toBeInTheDocument()
  fireEvent.click(plain!)
  expect(writeText).toHaveBeenLastCalledWith('plain')
})

test('a link to a file of the thread opens it beside the conversation, and a modified click its page', () => {
  const open = vi.fn()
  render(
    <FileLinks.Provider value={{ thread: 'abc123', repo: '/home/ann/silt', base: '', open }}>
      <Markdown text="See [the ADR](docs/adr/0164-deep-research.md), [lib.rs:12](/home/ann/silt/src/lib.rs#L12) and [the site](https://example.com)." />
    </FileLinks.Provider>,
  )
  const adr = screen.getByRole('link', { name: 'the ADR' })
  expect(adr.getAttribute('href')).toMatch(/\/t\/abc123\/files\/docs\/adr\/0164-deep-research\.md$/)
  fireEvent.click(adr)
  expect(open).toHaveBeenLastCalledWith({ path: 'docs/adr/0164-deep-research.md', lines: null, outside: false })
  fireEvent.click(screen.getByRole('link', { name: 'lib.rs:12' }))
  expect(open).toHaveBeenLastCalledWith({ path: 'src/lib.rs', lines: { start: 12, end: 12 }, outside: false })
  open.mockClear()
  fireEvent.click(adr, { ctrlKey: true })
  expect(open).not.toHaveBeenCalled()
  expect(screen.getByRole('link', { name: 'the site' })).toHaveAttribute('href', 'https://example.com')
})

test('without a thread, a relative link stays as written', () => {
  const { container } = render(<Markdown text="[the ADR](docs/adr/0164-deep-research.md)" />)
  expect(within(container).getByRole('link', { name: 'the ADR' })).toHaveAttribute('href', 'docs/adr/0164-deep-research.md')
})
