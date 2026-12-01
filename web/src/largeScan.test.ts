import { describe, expect, it } from 'vitest'
import type { LargeScan } from './api'
import { filesOf, projectScan, scanHead, scanOf } from './largeScan'

const scan = (over: Partial<LargeScan>): LargeScan => ({
  repo: 'github.com/acme/web',
  thread: '01a23267b112778ebe8a1ad2712c99a4',
  files: 41_203,
  bytes: 1.3 * 1024 ** 3,
  dir: 'web/node_modules',
  dir_files: 38_950,
  dir_bytes: 1024 ** 3,
  folder: false,
  ...over,
})

describe('large scans', () => {
  it('says what one scan took in, in counts people read', () => {
    expect(scanHead(scan({}))).toBe('One scan took in 41,203 new files, 1.3 GB')
    expect(filesOf(1)).toBe('1 file')
    expect(filesOf(38_950)).toBe('38,950 files')
  })

  it("finds a thread's warning by its whole id or its end", () => {
    const scans = [scan({})]
    expect(scanOf(scans, '01a23267b112778ebe8a1ad2712c99a4')).toBe(scans[0])
    expect(scanOf(scans, '1ad2712c99a4')).toBe(scans[0])
    expect(scanOf(scans, 'ffffffffffff')).toBeUndefined()
  })

  it("shows a project the largest of its threads' scans", () => {
    const small = scan({ thread: 'a', files: 6_000 })
    const large = scan({ thread: 'b', files: 9_000 })
    expect(projectScan([small, large, scan({ repo: 'other', files: 50_000 })], 'github.com/acme/web')).toBe(large)
  })
})
