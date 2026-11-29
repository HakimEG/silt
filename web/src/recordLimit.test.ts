import { expect, test } from 'vitest'
import type { RecordLimitView } from './api'
import { inheritedMib, overrideParts, parseLimit, projectSource, workspaceEffect } from './recordLimit'

const view = (workspace_mib: number | null, project_mib: number | null): RecordLimitView => ({
  workspace: 'work',
  workspace_mib,
  project_mib,
  effective_mib: project_mib ?? workspace_mib ?? 100,
  default_mib: 100,
})

test('a limit is a whole number of MiB from 1 to a TiB, or nothing', () => {
  expect(parseLimit('')).toEqual({ ok: true, mib: null })
  expect(parseLimit(' 20 ')).toEqual({ ok: true, mib: 20 })
  expect(parseLimit('1048576')).toEqual({ ok: true, mib: 1048576 })
  expect(parseLimit('0')).toEqual({ ok: false, error: 'The record limit is between 1 and 1048576 MiB, not 0.' })
  expect(parseLimit('1048577').ok).toBe(false)
  expect(parseLimit('1.5').ok).toBe(false)
  expect(parseLimit('-3').ok).toBe(false)
})

test("a workspace's limit says what applies, and which projects set their own", () => {
  expect(workspaceEffect('Work', null, 100)).toBe('Unset: projects here take the default, 100 MiB.')
  expect(workspaceEffect('Work', 20, 100)).toBe("Files over 20 MiB in Work's projects are kept by path and size.")
  expect(overrideParts([])).toEqual([])
  expect(overrideParts([{ name: 'game-client', mib: 2048 }])).toEqual([{ project: 'game-client' }, ' sets its own: 2048 MiB.'])
  expect(
    overrideParts([
      { name: 'a', mib: 1 },
      { name: 'b', mib: 2 },
    ]),
  ).toEqual([{ project: 'a' }, ' and ', { project: 'b' }, ' set their own.'])
  expect(
    overrideParts([
      { name: 'a', mib: 1 },
      { name: 'b', mib: 2 },
      { name: 'c', mib: 3 },
    ]),
  ).toEqual(['3 projects set their own.'])
})

test("a project's limit names where it comes from", () => {
  expect(projectSource(view(null, null), 'Work')).toBe('the default')
  expect(projectSource(view(20, null), 'Work')).toBe("workspace Work's")
  expect(projectSource(view(20, 2048), 'Work')).toBe("its own, above workspace Work's 20")
  expect(projectSource(view(null, 2048), 'Work')).toBe('its own, above the default 100')
  expect(inheritedMib(view(20, 2048))).toBe(20)
  expect(inheritedMib(view(null, null))).toBe(100)
})
