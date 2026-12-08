import { describe, expect, it } from 'vitest'
import { behindNote } from './filesBehind'

function said(files: number, looking: boolean): string | undefined {
  const note = behindNote({ files, looking })
  return note && `${note.before}${note.count ?? ''}${note.after}`
}

describe('behindNote', () => {
  it('says nothing when the files are caught up, or not known to be behind', () => {
    expect(behindNote(undefined)).toBeUndefined()
    expect(said(0, false)).toBeUndefined()
  })

  it('counts the files still to record', () => {
    expect(said(12400, false)).toBe('Recording 12,400 files. The changes here are those recorded so far.')
    expect(said(1, false)).toBe('Recording 1 file. The changes here are those recorded so far.')
    expect(behindNote({ files: 12400, looking: false })?.count).toBe('12,400')
  })

  it('says it is looking when nothing is counted yet', () => {
    expect(said(0, true)).toBe('Looking for changes in this thread\u2019s files. The changes here are those recorded so far.')
    expect(said(3, true)).toBe('Recording 3 files. The changes here are those recorded so far.')
  })
})
