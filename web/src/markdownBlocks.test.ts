import { describe, expect, it } from 'vitest'
import { healed, markdownBlocks } from './markdownBlocks'

describe('markdownBlocks', () => {
  it('cuts at blank lines between paragraphs and headings', () => {
    expect(markdownBlocks('# Title\n\nFirst.\n\nSecond')).toEqual(['# Title\n', 'First.\n', 'Second'])
  })

  it('keeps a fenced block whole, blank lines and all', () => {
    const text = 'Look:\n\n```rust\nfn a() {}\n\nfn b() {}\n```\n\nAfter'
    expect(markdownBlocks(text)).toEqual(['Look:\n', '```rust\nfn a() {}\n\nfn b() {}\n```\n', 'After'])
  })

  it("keeps a loose list's items and what's indented under them together", () => {
    const text = '- one\n\n- two\n\n  more of two\n\nThe end'
    expect(markdownBlocks(text)).toEqual(['- one\n\n- two\n\n  more of two\n', 'The end'])
  })

  it('leaves an unfinished fence open to the end', () => {
    expect(markdownBlocks('```\nstill\n\ngoing')).toEqual(['```\nstill\n\ngoing'])
  })

  it('gives back the text whole when joined', () => {
    const text = 'a\n\n\nb\n\n```\nx\n\n```\n\n1. c\n\n2. d'
    expect(markdownBlocks(text).join('\n')).toBe(text)
  })
})

describe('healed', () => {
  it('closes a path whose closing backtick has yet to come', () => {
    expect(healed('I changed `parse` in `crates/silt-acp/src/v')).toBe('I changed `parse` in `crates/silt-acp/src/v`')
  })

  it('shows a link to a file by its words while its target streams', () => {
    expect(healed('See [tool.rs:42](crates/silt-agents/src/to')).toBe('See tool.rs:42')
  })

  it('closes bold that has yet to end', () => {
    expect(healed('This is **important')).toBe('This is **important**')
  })

  it('leaves what is complete as it is', () => {
    for (const text of [
      'I changed `parse` in `src/v2.rs` and [tool.rs](src/tool.rs).',
      'It costs 20~25 ms.',
      '- > 25 of them',
      'From $5 to $10.',
      '5 * 3 = 15',
    ])
      expect(healed(text)).toBe(text)
  })

  it('leaves a fenced block that has yet to close alone', () => {
    expect(healed('```rust\nlet s = `a')).toBe('```rust\nlet s = `a')
  })
})
